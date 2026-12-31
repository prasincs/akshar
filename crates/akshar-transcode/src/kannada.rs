//! Pure-Rust Kannada legacy glyph-code (`Nudi`, `Baraha`) → Unicode converter.
//!
//! Legacy Kannada fonts draw Kannada shapes at Windows-1252 codes, so `ಕನ್ನಡ` is stored as
//! `PÀ£ÀßqÀ`. This module reads such text with the Nudi layout table and the reading rules of
//! the Kannada Legacy Encodings specification (`openkannada/legacy-encodings`, section 5):
//! longest-match glyph entries are gathered into syllables in drawing order and each syllable
//! is written in Unicode logical order (arkavattu first, subscripts after the cluster, split
//! vowel signs joined).
//!
//! - `#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

const VIRAMA: char = '\u{0CCD}'; // ್
const RA: char = '\u{0CB0}'; // ರ
const ANUSVARA: char = '\u{0C82}'; // ಂ
const NUKTA: char = '\u{0CBC}';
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

const NUDI_TABLE_TSV: &str = include_str!("kannada_nudi.tsv");

/// Entry kinds of a layout table (specification section 4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Letter,
    Base,
    Sign,
    Ottu,
    Arka,
    Mod,
    Aspirate,
    Nukta,
    Ignore,
    Literal,
}

struct Entry {
    kind: Kind,
    value: &'static str,
}

/// One legacy layout: glyph-code sequences and what each stands for.
struct Layout {
    entries: HashMap<Vec<u8>, Entry>,
    longest: usize,
    /// Split vowel signs that NFC does not join: `(parts, sign)`, in table order (section 5.5).
    joins: Vec<(String, &'static str)>,
    /// Consonants the layout can draw as a subscript (section 5.5).
    subscripts: Vec<char>,
}

impl Layout {
    fn parse(tsv: &'static str) -> Self {
        let mut ordered = Vec::new();
        let mut subscripts = Vec::new();
        for line in tsv.lines() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut columns = line.split('\t');
            let codes: Vec<u8> = columns
                .next()
                .unwrap_or_default()
                .split(' ')
                .map(|hex| u8::from_str_radix(hex, 16).expect("layout table: bad glyph code"))
                .collect();
            let kind = match columns.next() {
                Some("letter") => Kind::Letter,
                Some("base") => Kind::Base,
                Some("sign") => Kind::Sign,
                Some("ottu") => Kind::Ottu,
                Some("arka") => Kind::Arka,
                Some("mod") => Kind::Mod,
                Some("aspirate") => Kind::Aspirate,
                Some("nukta") => Kind::Nukta,
                Some("ignore") => Kind::Ignore,
                Some("literal") => Kind::Literal,
                other => panic!("layout table: unknown kind {other:?}"),
            };
            let value = columns.next().unwrap_or_default();
            let has_preference = columns.next().is_some_and(|p| !p.is_empty());
            if kind == Kind::Ottu && !has_preference {
                let mut chars = value.chars();
                if let (Some(c), None) = (chars.next(), chars.next()) {
                    subscripts.push(c);
                }
            }
            ordered.push((codes, Entry { kind, value }));
        }

        let is_vowel_sign_entry = |e: &Entry| {
            e.kind == Kind::Sign
                && e.value
                    .chars()
                    .next()
                    .is_some_and(|c| class(c) == Class::VowelSign)
        };
        let mut joins = Vec::new();
        for (codes, entry) in &ordered {
            if codes.len() < 2 || !is_vowel_sign_entry(entry) {
                continue;
            }
            let parts: Option<String> = codes
                .iter()
                .map(|code| {
                    ordered
                        .iter()
                        .find(|(c, e)| c.as_slice() == [*code] && is_vowel_sign_entry(e))
                        .map(|(_, e)| e.value)
                })
                .collect();
            if let Some(parts) = parts
                && nfc(&parts) != entry.value
            {
                joins.push((parts, entry.value));
            }
        }

        let longest = ordered
            .iter()
            .map(|(codes, _)| codes.len())
            .max()
            .unwrap_or(1);
        Self {
            entries: ordered.into_iter().collect(),
            longest,
            joins,
            subscripts,
        }
    }

    /// The entry with the most codes that equal the codes at `i` (section 5.2).
    fn longest_entry(&self, units: &[Unit], i: usize) -> Option<(&Entry, usize)> {
        let mut codes = Vec::with_capacity(self.longest);
        let mut best = None;
        for unit in units.iter().skip(i).take(self.longest) {
            let Unit::Code(code) = unit else { break };
            codes.push(*code);
            if let Some(entry) = self.entries.get(codes.as_slice()) {
                best = Some((entry, codes.len()));
            }
        }
        best
    }
}

fn nudi_layout() -> &'static Layout {
    static LAYOUT: OnceLock<Layout> = OnceLock::new();
    LAYOUT.get_or_init(|| Layout::parse(NUDI_TABLE_TSV))
}

/// Character classes of specification section 3.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    Vowel,
    Consonant,
    VowelSign,
    Modifier,
    Other,
}

fn class(c: char) -> Class {
    match c {
        '\u{0C85}'..='\u{0C8C}'
        | '\u{0C8E}'..='\u{0C90}'
        | '\u{0C92}'..='\u{0C94}'
        | '\u{0CE0}'
        | '\u{0CE1}' => Class::Vowel,
        '\u{0C95}'..='\u{0CA8}'
        | '\u{0CAA}'..='\u{0CB3}'
        | '\u{0CB5}'..='\u{0CB9}'
        | '\u{0CDE}' => Class::Consonant,
        '\u{0CBE}'..='\u{0CC4}'
        | '\u{0CC6}'..='\u{0CC8}'
        | '\u{0CCA}'..='\u{0CCC}'
        | '\u{0CD5}'
        | '\u{0CD6}'
        | '\u{0CE2}'
        | '\u{0CE3}' => Class::VowelSign,
        '\u{0C81}'..='\u{0C83}'
        | '\u{0CF1}'..='\u{0CF3}'
        | '\u{0951}'..='\u{0954}'
        | '\u{1CD0}'..='\u{1CD2}'
        | '\u{1CD4}'..='\u{1CE8}'
        | '\u{1CED}'
        | '\u{1CF4}'
        | '\u{1CF7}'..='\u{1CF9}' => Class::Modifier,
        _ => Class::Other,
    }
}

fn is_letter_char(c: char) -> bool {
    matches!(class(c), Class::Vowel | Class::Consonant | Class::VowelSign)
}

/// Characters that carry no legacy Kannada and pass through unreported (section 3.2).
fn is_passing(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '\u{21}'..='\u{2F}'
                | '\u{3A}'..='\u{40}'
                | '\u{5B}'..='\u{60}'
                | '\u{7B}'..='\u{7E}'
                | '\u{2010}'..='\u{2027}'
                | '\u{0C80}'..='\u{0CFF}'
                | '\u{0964}'
                | '\u{0965}'
                | ZWNJ
                | ZWJ
        )
}

/// NFC for one Kannada syllable: joins split vowel signs (section 3.3).
///
/// The only canonical compositions in the Kannada block are these five, all between adjacent
/// characters of combining class 0, so a single left-to-right pass is exact.
fn nfc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let joined = match (out.chars().next_back(), c) {
            (Some('\u{0CBF}'), '\u{0CD5}') => Some('\u{0CC0}'),
            (Some('\u{0CC6}'), '\u{0CD5}') => Some('\u{0CC7}'),
            (Some('\u{0CC6}'), '\u{0CD6}') => Some('\u{0CC8}'),
            (Some('\u{0CC6}'), '\u{0CC2}') => Some('\u{0CCA}'),
            (Some('\u{0CCA}'), '\u{0CD5}') => Some('\u{0CCB}'),
            _ => None,
        };
        if let Some(joined) = joined {
            out.pop();
            out.push(joined);
        } else {
            out.push(c);
        }
    }
    out
}

/// Windows-1252 characters of codes `80..=9F`; the 5 undefined codes are C1 controls.
const CP1252_HIGH: [char; 32] = [
    '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8D}', 'Ž', '\u{8F}',
    '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9D}', 'ž', 'Ÿ',
];

fn code_char(code: u8) -> char {
    match code {
        0x80..=0x9F => CP1252_HIGH[usize::from(code - 0x80)],
        _ => char::from(code),
    }
}

/// One input position: a glyph code, or a character Windows-1252 cannot encode (section 5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unit {
    Code(u8),
    Other(char),
}

impl Unit {
    fn of(c: char) -> Self {
        match c {
            // Latin-1: text decoded byte-for-byte carries codes 80..=9F as C1 controls.
            '\u{00}'..='\u{FF}' => Self::Code(c as u8),
            // PDF ToUnicode maps name codes B5 and AF either way (Adobe Glyph List `mu`, `macron`).
            '\u{03BC}' => Self::Code(0xB5),
            '\u{02C9}' => Self::Code(0xAF),
            _ => match CP1252_HIGH.iter().position(|&high| high == c) {
                Some(i) => Self::Code(0x80 + i as u8),
                None => Self::Other(c),
            },
        }
    }

    fn char(self) -> char {
        match self {
            Self::Code(code) => code_char(code),
            Self::Other(c) => c,
        }
    }
}

/// Reader options of specification section 5.7.
#[derive(Debug, Clone, Copy)]
struct ReadOptions {
    /// Read a `0` typed between letters as the anusvara.
    zero_as_anusvara: bool,
    /// Write ASCII digits as Kannada digits (the `k` variants of the numbered Nudi fonts).
    kannada_digits: bool,
}

impl Default for ReadOptions {
    fn default() -> Self {
        Self {
            zero_as_anusvara: true,
            kannada_digits: false,
        }
    }
}

/// The result of reading legacy text (section 6).
#[derive(Debug, Default, PartialEq, Eq)]
struct Reading {
    text: String,
    /// Input positions of codes that could not be placed.
    unknown: Vec<usize>,
    /// Code-point ranges of `text` that are not valid syllables, end excluded.
    malformed: Vec<(usize, usize)>,
}

/// The open syllable of section 5.3, in drawing order.
#[derive(Default)]
struct Syllable {
    letter: Vec<char>,
    needs_sign: bool,
    signed: bool,
    signs: String,
    virama: bool,
    ottus: Vec<char>,
    arka: bool,
    nukta: bool,
    mods: Vec<char>,
    rejected: String,
}

impl Syllable {
    /// Adds a mark; `false` when its codes are rejected.
    fn add(&mut self, entry: &Entry) -> bool {
        match entry.kind {
            Kind::Sign => {
                self.signed = true;
                if entry.value.starts_with(VIRAMA) {
                    return !std::mem::replace(&mut self.virama, true);
                }
                self.signs.push_str(entry.value);
                true
            }
            Kind::Ottu => {
                for c in entry.value.chars() {
                    if class(c) == Class::Consonant {
                        self.ottus.push(c);
                    } else {
                        self.signed = true;
                        self.signs.push(c);
                    }
                }
                true
            }
            Kind::Arka => !std::mem::replace(&mut self.arka, true),
            Kind::Nukta => !std::mem::replace(&mut self.nukta, true),
            Kind::Mod => {
                self.mods.extend(entry.value.chars());
                true
            }
            _ => false,
        }
    }

    /// Applies a mahaprana stroke; `false` when the first letter has no aspirate.
    fn aspirate(&mut self) -> bool {
        let aspirate = match self.letter.first() {
            Some('ಪ') => 'ಫ',
            Some('ಬ') => 'ಭ',
            Some('ಡ') => 'ಢ',
            Some('ದ') => 'ಧ',
            _ => return false,
        };
        self.letter[0] = aspirate;
        true
    }

    /// The syllable in logical order and whether it is well formed (section 5.5).
    fn text(&self, joins: &[(String, &str)]) -> (String, bool) {
        let letter = &self.letter;
        let mut end = usize::from(!letter.is_empty());
        while end + 1 < letter.len()
            && letter[end] == VIRAMA
            && class(letter[end + 1]) == Class::Consonant
        {
            end += 2;
        }
        if end >= 3 && letter[end - 2] == VIRAMA && letter[end - 1] == RA {
            end -= 2;
        }
        let full_ra = letter[..end] == [RA] && !self.ottus.is_empty() && !self.arka;

        let mut s = String::new();
        if self.arka {
            s.extend([RA, VIRAMA]);
        }
        s.extend(letter.first());
        if self.nukta {
            s.push(NUKTA);
        }
        s.extend(letter.iter().take(end).skip(1));
        if full_ra {
            s.push(ZWJ);
        }
        for ottu in &self.ottus {
            s.extend([VIRAMA, *ottu]);
        }
        s.extend(&letter[end..]);
        let mut signs = self.signs.clone();
        for (parts, sign) in joins {
            signs = signs.replace(parts.as_str(), sign);
        }
        s.push_str(&signs);
        if self.virama {
            s.push(VIRAMA);
        }
        s.extend(&self.mods);
        let s = nfc(&s);

        let first = letter.first().map(|&c| class(c));
        let vowel_signs = s.chars().filter(|&c| class(c) == Class::VowelSign).count();
        let on_vowel = first == Some(Class::Vowel);
        let aa_ya = letter[..] == ['ಆ'] && self.ottus[..] == ['ಯ'];
        let malformed = (self.needs_sign && !self.signed)
            || vowel_signs > 1
            || (self.virama && vowel_signs > 0)
            || (on_vowel && (self.arka || self.signed || (!self.ottus.is_empty() && !aa_ya)))
            || (self.nukta && (full_ra || first != Some(Class::Consonant)))
            || self
                .mods
                .windows(2)
                .any(|pair| pair[0] == pair[1] && class(pair[0]) == Class::Modifier);
        (s, !malformed)
    }
}

/// Reads legacy text in a layout, following specification section 5 step by step.
struct Reader<'a> {
    layout: &'a Layout,
    out: String,
    out_chars: usize,
    unknown: Vec<usize>,
    malformed: Vec<(usize, usize)>,
    syllable: Option<Syllable>,
    after_virama: bool,
}

impl<'a> Reader<'a> {
    fn new(layout: &'a Layout) -> Self {
        Self {
            layout,
            out: String::new(),
            out_chars: 0,
            unknown: Vec::new(),
            malformed: Vec::new(),
            syllable: None,
            after_virama: false,
        }
    }

    fn write(&mut self, text: &str) {
        self.out.push_str(text);
        self.out_chars += text.chars().count();
    }

    fn write_char(&mut self, c: char) {
        self.out.push(c);
        self.out_chars += 1;
    }

    fn close(&mut self) {
        let follows_virama = std::mem::take(&mut self.after_virama);
        let Some(syllable) = self.syllable.take() else {
            return;
        };
        let mut head = syllable.letter.first().copied();
        if follows_virama && head.is_some_and(|c| class(c) == Class::Consonant) {
            // An explicit virama before a consonant that could have been a subscript, or after
            // ರ on its own, which could have been the arkavattu, keeps a ZWNJ.
            let lone_ra = self
                .out
                .strip_suffix([RA, VIRAMA].iter().collect::<String>().as_str())
                .is_some_and(|before| !before.ends_with([VIRAMA, ZWJ]));
            if syllable.arka {
                head = Some(RA);
            }
            if lone_ra || head.is_some_and(|c| self.layout.subscripts.contains(&c)) {
                self.write_char(ZWNJ);
            }
        }
        let (text, valid) = syllable.text(&self.layout.joins);
        let start = self.out_chars;
        self.write(&text);
        self.write(&syllable.rejected);
        if !valid {
            self.malformed.push((start, self.out_chars));
        }
    }

    /// A position no entry matched (section 5.6).
    fn plain(&mut self, units: &[Unit], i: usize, options: ReadOptions) {
        let c = units[i].char();
        let starts_syllable = match units.get(i + 1) {
            Some(Unit::Other(next)) => is_letter_char(*next),
            _ => self
                .layout
                .longest_entry(units, i + 1)
                .is_some_and(|(entry, _)| matches!(entry.kind, Kind::Letter | Kind::Base)),
        };
        self.close();
        match c.to_digit(10).filter(|_| c.is_ascii_digit()) {
            Some(0)
                if options.zero_as_anusvara
                    && starts_syllable
                    && self.out.chars().next_back().is_some_and(is_letter_char) =>
            {
                self.write_char(ANUSVARA);
            }
            Some(digit) if options.kannada_digits => {
                self.write_char(char::from_u32(0x0CE6 + digit).unwrap_or(c));
            }
            Some(_) => self.write_char(c),
            None => {
                if !is_passing(c) {
                    self.unknown.push(i);
                }
                self.write_char(c);
            }
        }
    }

    /// A mark with no syllable to join (section 5.4).
    fn stray(&mut self, entry: &Entry, units: &[Unit], i: usize, n: usize) {
        let mut stray = String::new();
        match entry.kind {
            Kind::Sign | Kind::Mod => stray.push_str(entry.value),
            Kind::Nukta => stray.push(NUKTA),
            Kind::Ottu => {
                for c in entry.value.chars() {
                    if class(c) == Class::Consonant {
                        stray.push(VIRAMA);
                    }
                    stray.push(c);
                }
            }
            _ => {}
        }
        if stray.is_empty() {
            self.unknown.extend(i..i + n);
            for unit in &units[i..i + n] {
                self.write_char(unit.char());
            }
        } else {
            let start = self.out_chars;
            self.write(&stray);
            self.malformed.push((start, self.out_chars));
        }
    }

    fn read(mut self, units: &[Unit], options: ReadOptions) -> Reading {
        let mut i = 0;
        while i < units.len() {
            let found = self
                .layout
                .longest_entry(units, i)
                .filter(|_| self.syllable.is_some() || !units[i].char().is_whitespace());
            let Some((entry, n)) = found else {
                self.plain(units, i, options);
                i += 1;
                continue;
            };
            match entry.kind {
                Kind::Letter | Kind::Base => {
                    let closing = self.syllable.is_some();
                    self.close();
                    self.after_virama = closing && self.out.ends_with(VIRAMA);
                    self.syllable = Some(Syllable {
                        letter: entry.value.chars().collect(),
                        needs_sign: entry.kind == Kind::Base,
                        ..Syllable::default()
                    });
                }
                Kind::Ignore => {}
                Kind::Literal => {
                    self.close();
                    self.write(entry.value);
                }
                Kind::Aspirate => {
                    // With no letter to turn the stroke is reported but, unlike every other
                    // unplaced code, written nowhere (sections 5.3 and 6).
                    if !self.syllable.as_mut().is_some_and(Syllable::aspirate) {
                        self.unknown.extend(i..i + n);
                    }
                }
                _ => match self.syllable.as_mut() {
                    Some(syllable) => {
                        if !syllable.add(entry) {
                            syllable
                                .rejected
                                .extend(units[i..i + n].iter().map(|unit| unit.char()));
                            self.unknown.extend(i..i + n);
                        }
                    }
                    None => self.stray(entry, units, i, n),
                },
            }
            i += n;
        }
        self.close();
        Reading {
            text: self.out,
            unknown: self.unknown,
            malformed: self.malformed,
        }
    }
}

fn read_nudi(src: &str, options: ReadOptions) -> Reading {
    let units: Vec<Unit> = src.chars().map(Unit::of).collect();
    Reader::new(nudi_layout()).read(&units, options)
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
        '\u{2013}'
            | '\u{2014}'
            | '\u{2018}'
            | '\u{2019}'
            | '\u{201C}'
            | '\u{201D}'
            | '\u{2022}'
            | '\u{2026}'
            | '\u{00B0}'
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
///
/// Codes the layout cannot place are kept as their Windows-1252 characters, so
/// [`scan_unmapped`] finds them in the output. The one exception, required by the
/// specification (sections 5.3 and 6), is a mahaprana stroke with no letter to turn: it draws
/// only a stray tick beside the letter, so it is left out of the text.
pub fn convert_kannada_to_unicode(src: &str, font: KannadaFont) -> String {
    if src.is_empty() || font == KannadaFont::Unicode {
        return src.to_owned();
    }
    read_nudi(&crate::normalize_pua_cow(src), ReadOptions::default()).text
}

/// Convert mixed legacy Kannada + English / already-Unicode Kannada text.
///
/// A whitespace-separated token is legacy when it has a non-ASCII glyph code and no Unicode
/// Kannada. Neighbouring legacy tokens are read together with the white space between them, so
/// a sign typed after a space still joins its syllable; every other token passes through.
pub fn convert_kannada_mixed(src: &str, font: KannadaFont) -> String {
    if src.is_empty() || font == KannadaFont::Unicode {
        return src.to_owned();
    }
    let normalized = crate::normalize_pua_cow(src);
    if !normalized.chars().any(is_kannada_extended_char) {
        return normalized.into_owned();
    }
    // Alternating runs of white space and tokens: (start, end, is_whitespace).
    let mut segments: Vec<(usize, usize, bool)> = Vec::new();
    for (idx, ch) in normalized.char_indices() {
        let whitespace = ch.is_whitespace();
        match segments.last_mut() {
            Some((_, end, last)) if *last == whitespace => *end = idx + ch.len_utf8(),
            _ => segments.push((idx, idx + ch.len_utf8(), whitespace)),
        }
    }
    let is_legacy = |&(start, end, whitespace): &(usize, usize, bool)| {
        let token = &normalized[start..end];
        !whitespace && !has_kannada_unicode(token) && token.chars().any(is_kannada_extended_char)
    };

    let mut out = String::with_capacity(normalized.len());
    let mut k = 0;
    while k < segments.len() {
        let (start, mut end, _) = segments[k];
        if is_legacy(&segments[k]) {
            while segments.get(k + 2).is_some_and(is_legacy) {
                k += 2;
                end = segments[k].1;
            }
            out.push_str(&read_nudi(&normalized[start..end], ReadOptions::default()).text);
        } else {
            out.push_str(&normalized[start..end]);
        }
        k += 1;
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

    fn nudi(src: &str) -> String {
        convert_kannada_to_unicode(src, KannadaFont::Nudi)
    }

    fn codes(hex: &str) -> String {
        hex.split(' ')
            .map(|h| code_char(u8::from_str_radix(h, 16).unwrap()))
            .collect()
    }

    #[test]
    fn nudi_words_convert_to_unicode() {
        for (legacy, unicode) in [
            ("PÀ£ÀßqÀ", "ಕನ್ನಡ"),
            ("PÀ£ÁðlPÀ", "ಕರ್ನಾಟಕ"),
            ("¸ÀPÁðgÀ", "ಸರ್ಕಾರ"),
            ("£ÀªÀÄ¸ÁÌgÀ", "ನಮಸ್ಕಾರ"),
            ("¨ÉAUÀ¼ÀÆgÀÄ", "ಬೆಂಗಳೂರು"),
            ("gÁdå¥ÀvÀæ", "ರಾಜ್ಯಪತ್ರ"),
            ("CfðzÁgÀgÀ ºÉ¸ÀgÀÄ", "ಅರ್ಜಿದಾರರ ಹೆಸರು"),
            ("«¼Á¸À", "ವಿಳಾಸ"),
            ("¢£ÁAPÀ", "ದಿನಾಂಕ"),
            ("¸ÀASÉå", "ಸಂಖ್ಯೆ"),
            ("eÁÕ£À", "ಜ್ಞಾನ"),
            ("PÀëªÉÄ", "ಕ್ಷಮೆ"),
            ("²æÃ", "ಶ್ರೀ"),
            ("UÁæªÀÄ", "ಗ್ರಾಮ"),
        ] {
            assert_eq!(nudi(legacy), unicode, "{legacy}");
        }
    }

    /// The worked examples of specification section 5.8.
    #[test]
    fn syllables_are_written_in_logical_order() {
        for (hex, unicode, rule) in [
            (
                "50 C0 A3 C0 DF 71 C0",
                "ಕನ್ನಡ",
                "subscript after its consonant",
            ),
            ("50 C9 C6 C3", "ಕೋ", "split vowel signs join"),
            ("50 C0 F0", "ರ್ಕ", "arkavattu is drawn last, read first"),
            ("A5 73 C0", "ಫ", "mahaprana stroke"),
            ("6D EF A3 C0", "ಟ್\u{200C}ನ", "visible virama keeps a ZWNJ"),
            (
                "50 C1 67 C0 E5",
                "ಕಾರ\u{200D}್ಯ",
                "ರ in full with a subscript",
            ),
        ] {
            assert_eq!(nudi(&codes(hex)), unicode, "{rule}");
        }
    }

    #[test]
    fn digits_and_zero_as_anusvara() {
        assert_eq!(nudi("2026"), "2026");
        assert_eq!(nudi(&codes("67 C0 30 55 C0")), "ರಂಗ"); // 0 between letters
        assert_eq!(nudi(&codes("67 C0 30 20 55 C0")), "ರ0 ಗ"); // 0 before a space
        let kannada_digits = ReadOptions {
            kannada_digits: true,
            ..ReadOptions::default()
        };
        assert_eq!(read_nudi("2026", kannada_digits).text, "೨೦೨೬");
    }

    #[test]
    fn unplaced_codes_are_kept_and_reported() {
        // 81 has no Nudi glyph; a second arkavattu (F0 F0) is rejected and kept after the syllable.
        let reading = read_nudi(&codes("50 C0 81"), ReadOptions::default());
        assert_eq!(
            (reading.text.as_str(), &reading.unknown[..]),
            ("ಕ\u{81}", &[2][..])
        );
        let reading = read_nudi(&codes("50 C0 F0 F0"), ReadOptions::default());
        assert_eq!(
            (reading.text.as_str(), &reading.unknown[..]),
            ("ರ್ಕð", &[3][..])
        );
        assert_eq!(scan_unmapped(&reading.text).get(&'ð'), Some(&1));
        // A mahaprana stroke with no letter to turn is the one unplaced code left out of the text.
        for (hex, text, unknown) in [("73", "", 0), ("50 C0 73", "ಕ", 2)] {
            let reading = read_nudi(&codes(hex), ReadOptions::default());
            assert_eq!(
                (reading.text.as_str(), &reading.unknown[..]),
                (text, &[unknown][..])
            );
        }
        // A consonant shape with no head stroke is a malformed syllable.
        assert_eq!(read_nudi("P", ReadOptions::default()).malformed, [(0, 1)]);
    }

    #[test]
    fn input_forms_reach_the_same_codes() {
        let word = "PÀ£ÀßqÀ";
        let pua: String = word
            .chars()
            .map(|c| char::from_u32(0xF000 + c as u32).unwrap())
            .collect();
        assert_eq!(nudi(&pua), "ಕನ್ನಡ");
        // 8A draws a dash: `Š` in Windows-1252 text, U+008A in text decoded as Latin-1.
        assert_eq!(
            (nudi("Š"), nudi("\u{8A}")),
            ("–".to_string(), "–".to_string())
        );
        // B5 (ಷ) and AF (ಲ) arrive from PDFs as either Adobe Glyph List reading.
        assert_eq!(nudi("\u{03BC}À\u{02C9}"), nudi("\u{00B5}À\u{00AF}"));
        assert_eq!(nudi("\u{00B5}À"), "ಷ");
        // Unicode Kannada next to legacy text is left alone.
        assert_eq!(nudi("ಕರ್ನಾಟಕ PÀ£ÀßqÀ"), "ಕರ್ನಾಟಕ ಕನ್ನಡ");
    }

    #[test]
    fn fonts_and_detection() {
        assert_eq!(
            convert_kannada_to_unicode("PÀ£ÀßqÀ", KannadaFont::Baraha),
            "ಕನ್ನಡ"
        );
        assert_eq!(
            convert_kannada_to_unicode("PÀ£ÀßqÀ", KannadaFont::Unicode),
            "PÀ£ÀßqÀ"
        );
        assert!(has_kannada_unicode("ಕರ್ನಾಟಕ"));
        assert!(!has_kannada_unicode("नेपाल सरकार"));
        assert!(!has_kannada_unicode("আমার বাংলা"));
        assert!(!looks_like_kannada_legacy("Plain English"));
        assert!(looks_like_kannada_legacy("PÀ£ÀßqÀ"));
        assert_eq!(KannadaFont::from_label("Nudi"), Some(KannadaFont::Nudi));
        assert_eq!(KannadaFont::from_label("Baraha"), Some(KannadaFont::Baraha));
        assert_eq!(KannadaFont::from_label("BRH"), Some(KannadaFont::Baraha));
        assert_eq!(
            KannadaFont::from_label("Kuvempu"),
            Some(KannadaFont::Kuvempu)
        );
        assert_eq!(KannadaFont::from_label("very-long-invalid-font-name"), None);
        assert!(scan_unmapped("ಕರ್ನಾಟಕ ಸರ್ಕಾರ").is_empty());
    }

    #[test]
    fn mixed_text_converts_only_legacy_tokens() {
        assert_eq!(
            convert_kannada_mixed("GO No. 2026: ಕರ್ನಾಟಕ ¸ÀPÁðgÀ  DzÉÃ±À", KannadaFont::Nudi),
            "GO No. 2026: ಕರ್ನಾಟಕ ಸರ್ಕಾರ  ಆದೇಶ"
        );
        assert_eq!(
            convert_kannada_mixed("Plain English", KannadaFont::Nudi),
            "Plain English"
        );
        assert_eq!(
            convert_kannada_mixed(" PÀ£ÀßqÀ\n", KannadaFont::Nudi),
            " ಕನ್ನಡ\n"
        );
    }

    #[test]
    fn table_follows_the_upstream_rules() {
        let layout = nudi_layout();
        assert_eq!(layout.entries.len(), 156);
        assert_eq!(layout.longest, 4);
        // Every Nudi split sign already joins under NFC, so the table needs no sign joins.
        assert!(layout.joins.is_empty());
        assert!(layout.subscripts.contains(&'ನ') && layout.subscripts.contains(&'ಯ'));
        for (codes, entry) in &layout.entries {
            let value_is_empty = entry.value.is_empty();
            match entry.kind {
                Kind::Arka | Kind::Aspirate | Kind::Nukta | Kind::Ignore => assert!(value_is_empty),
                Kind::Letter | Kind::Base | Kind::Ottu | Kind::Mod | Kind::Literal => {
                    assert!(!value_is_empty, "{codes:02X?}")
                }
                Kind::Sign => {}
            }
        }
    }

    /// Upstream edge cases: every reading rule, including the unknown and malformed reports.
    #[test]
    fn upstream_edge_cases_match() {
        let cases = include_str!("../tests/kannada_oracle/nudi_edge_cases.tsv");
        let mut checked = 0;
        for line in cases
            .lines()
            .filter(|l| !l.starts_with('#') && !l.is_empty())
        {
            let cols: Vec<&str> = line.split('\t').collect();
            let (id, options, hex, expected) = (cols[0], cols[3], cols[4], cols[5]);
            let expected: serde_json::Value = serde_json::from_str(expected).unwrap();
            let options = ReadOptions {
                zero_as_anusvara: options.contains("zero_as_anusvara"),
                kannada_digits: options.contains("kannada_digits"),
            };
            let reading = read_nudi(&codes(hex), options);
            let actual = serde_json::json!({
                "text": reading.text,
                "unknown": reading.unknown,
                "malformed": reading.malformed,
            });
            assert_eq!(actual, expected, "{id}: {} ({})", cols[7], cols[6]);
            checked += 1;
        }
        assert_eq!(checked, 25);
    }
}
