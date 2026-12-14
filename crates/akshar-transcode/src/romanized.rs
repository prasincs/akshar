//! Pure-Rust, zero-I/O, `wasm32`-compatible Nepali Romanized -> Unicode Devanagari
//! transliterator. Existing Devanagari Unicode passes through untouched so users can
//! freely mix Romanized typing and direct Unicode input/paste.

const CONSONANTS: &[(&str, &str)] = &[
    ("ksh", "क्ष"),
    ("chh", "छ"),
    ("cch", "च्छ"),
    ("ngh", "ङ्घ"),
    ("ngg", "ङ्ग"),
    ("shr", "श्र"),
    ("gy", "ज्ञ"),
    ("tr", "त्र"),
    ("kh", "ख"),
    ("gh", "घ"),
    ("Ng", "ङ"),
    ("ch", "च"),
    ("jh", "झ"),
    ("yn", "ञ"),
    ("Th", "ठ"),
    ("Dh", "ढ"),
    ("th", "थ"),
    ("dh", "ध"),
    ("ph", "फ"),
    ("bh", "भ"),
    ("sh", "श"),
    ("Sh", "ष"),
    ("k", "क"),
    ("g", "ग"),
    ("c", "च"),
    ("j", "ज"),
    ("z", "ज"),
    ("T", "ट"),
    ("D", "ड"),
    ("N", "ण"),
    ("t", "त"),
    ("d", "द"),
    ("n", "न"),
    ("p", "प"),
    ("f", "फ"),
    ("b", "ब"),
    ("m", "म"),
    ("y", "य"),
    ("r", "र"),
    ("l", "ल"),
    ("v", "व"),
    ("w", "व"),
    ("S", "ष"),
    ("s", "स"),
    ("h", "ह"),
    ("q", "क"),
    ("x", "क्ष"),
];

/// `(roman, independent_vowel, dependent_matra)`
const VOWELS: &[(&str, &str, &str)] = &[
    ("rri", "ऋ", "ृ"),
    ("aa", "आ", "ा"),
    ("ii", "ई", "ी"),
    ("ee", "ई", "ी"),
    ("uu", "ऊ", "ू"),
    ("oo", "ऊ", "ू"),
    ("ai", "ऐ", "ै"),
    ("au", "औ", "ौ"),
    ("ou", "औ", "ौ"),
    ("A", "आ", "ा"),
    ("I", "ई", "ी"),
    ("U", "ऊ", "ू"),
    ("R", "ऋ", "ृ"),
    ("a", "अ", ""),
    ("i", "इ", "ि"),
    ("u", "उ", "ु"),
    ("e", "ए", "े"),
    ("o", "ओ", "ो"),
];

/// Convert Nepali Romanized ASCII input into Unicode Devanagari.
///
/// - Standard phonetic/ITRANS rules (`nepaal` -> `नेपाल`, `kaaryaalaya` -> `कार्यालय`,
///   `sharta` -> `शर्त`, `bikrii` -> `बिक्री`, `saMvidhaan` -> `संविधान`, `swiikRti` -> `स्वीकृति`).
/// - Wrap literal English/numbers in backticks (e.g. `` `Writ No. 079` ``) to preserve them verbatim.
/// - Existing Unicode Devanagari passes through untouched.
pub fn romanized_to_devanagari(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 3);
    let mut rest = input;
    let mut in_literal_ticks = false;

    while !rest.is_empty() {
        let ch = rest.chars().next().unwrap();

        // Backtick literal escape for inline English/docket numbers
        if ch == '`' {
            in_literal_ticks = !in_literal_ticks;
            rest = &rest[1..];
            continue;
        }
        if in_literal_ticks {
            out.push(ch);
            rest = &rest[ch.len_utf8()..];
            continue;
        }

        // Pass through whitespace and already-Devanagari characters untouched
        if ch.is_whitespace() || ('\u{0900}'..='\u{097F}').contains(&ch) {
            out.push(ch);
            rest = &rest[ch.len_utf8()..];
            continue;
        }

        // Special modifiers
        if ch == 'M' || ch == '~' {
            out.push('ं');
            rest = &rest[1..];
            continue;
        }
        if ch == '*' || ch == '^' {
            out.push('ँ');
            rest = &rest[1..];
            continue;
        }
        if ch == 'H' {
            out.push('ः');
            rest = &rest[1..];
            continue;
        }
        if ch == '\\' {
            out.push('्');
            rest = &rest[1..];
            continue;
        }

        // Sentence punctuation: `..` -> `.`, single `.` -> `।` (unless between digits like 8.50)
        if let Some(after) = rest.strip_prefix("..") {
            out.push('.');
            rest = after;
            continue;
        }
        if ch == '.' {
            let next_ch = rest[1..].chars().next();
            let next_is_digit_or_ws = next_ch.is_some_and(|c| c.is_ascii_digit() || c.is_whitespace());
            let prev_is_dev_digit = out.chars().last().is_some_and(|c| ('०'..='९').contains(&c));
            if prev_is_dev_digit && next_is_digit_or_ws {
                out.push('.');
            } else {
                out.push('।');
            }
            rest = &rest[1..];
            continue;
        }

        // Digits -> Devanagari numerals `०-९`
        if ch.is_ascii_digit() {
            let dev_digit = char::from_u32('०' as u32 + (ch as u32 - '0' as u32)).unwrap_or(ch);
            out.push(dev_digit);
            rest = &rest[1..];
            continue;
        }

        // Fold non-ITRANS uppercase ASCII letters (B,C,E,F,G,J,K,L,O,P,Q,V,W,X,Y,Z) to lowercase
        // so capitalized names like "Prashaasan", "Bahadur", "Kathmandu" transliterate cleanly.
        let folded_buf;
        let working = if matches!(
            ch,
            'B' | 'C' | 'E' | 'F' | 'G' | 'J' | 'K' | 'L' | 'O' | 'P' | 'Q' | 'V' | 'W' | 'X' | 'Y' | 'Z'
        ) {
            folded_buf = format!("{}{}", ch.to_ascii_lowercase(), &rest[1..]);
            folded_buf.as_str()
        } else {
            rest
        };

        // Try consonant cluster + optional following vowel
        if let Some((cons_len, cons_dev)) = match_consonant(working) {
            out.push_str(cons_dev);
            rest = &rest[cons_len..];

            if let Some((v_len, _, matra)) = match_vowel(rest) {
                out.push_str(matra);
                rest = &rest[v_len..];
            } else if match_consonant(rest).is_some() {
                // Immediately followed by another consonant -> insert halant to form conjunct
                out.push('्');
            }
            continue;
        }

        // Try independent vowel
        if let Some((v_len, indep, _)) = match_vowel(working) {
            out.push_str(indep);
            rest = &rest[v_len..];
            continue;
        }

        // Fallback: preserve punctuation/other characters verbatim
        out.push(ch);
        rest = &rest[ch.len_utf8()..];
    }

    out
}

fn match_consonant(s: &str) -> Option<(usize, &'static str)> {
    for &(rom, dev) in CONSONANTS {
        if s.starts_with(rom) {
            return Some((rom.len(), dev));
        }
    }
    None
}

fn match_vowel(s: &str) -> Option<(usize, &'static str, &'static str)> {
    for &(rom, indep, matra) in VOWELS {
        if s.starts_with(rom) {
            return Some((rom.len(), indep, matra));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transliterates_common_nepali_legal_words() {
        assert_eq!(romanized_to_devanagari("nepaal"), "नेपाल");
        assert_eq!(romanized_to_devanagari("sarakaar"), "सरकार");
        assert_eq!(romanized_to_devanagari("kaaryaalaya"), "कार्यालय");
        assert_eq!(romanized_to_devanagari("sharta"), "शर्त");
        assert_eq!(romanized_to_devanagari("shartaharuu"), "शर्तहरू");
        assert_eq!(romanized_to_devanagari("bikrii"), "बिक्री");
        assert_eq!(romanized_to_devanagari("dartaa"), "दर्ता");
        assert_eq!(romanized_to_devanagari("nirmaaN"), "निर्माण");
        assert_eq!(romanized_to_devanagari("swiikRti"), "स्वीकृति");
        assert_eq!(romanized_to_devanagari("saMvidhaan"), "संविधान");
        assert_eq!(romanized_to_devanagari("2081/04/15"), "२०८१/०४/१५");
    }

    #[test]
    fn preserves_existing_unicode_and_backtick_english() {
        assert_eq!(
            romanized_to_devanagari("नेपाल `Writ No. 079` sarakaar."),
            "नेपाल Writ No. 079 सरकार।"
        );
    }

    #[test]
    fn fixes_gya_tra_ny_ng_uppercase_and_list_periods() {
        assert_eq!(romanized_to_devanagari("gyaan"), "ज्ञान");
        assert_eq!(romanized_to_devanagari("vigyaan"), "विज्ञान");
        assert_eq!(romanized_to_devanagari("mantraalaya"), "मन्त्रालय");
        assert_eq!(romanized_to_devanagari("nyaayaalaya"), "न्यायालय");
        assert_eq!(romanized_to_devanagari("dhanyavaad"), "धन्यवाद");
        assert_eq!(romanized_to_devanagari("ullanghan"), "उल्लङ्घन");
        assert_eq!(romanized_to_devanagari("Prashaasan sammaan"), "प्रशासन सम्मान");
        assert_eq!(romanized_to_devanagari("Gaurav Bahaadur"), "गौरव बहादुर");
        assert_eq!(romanized_to_devanagari("icchaa"), "इच्छा");
        assert_eq!(romanized_to_devanagari("1. nepaal"), "१. नेपाल");
    }
}
