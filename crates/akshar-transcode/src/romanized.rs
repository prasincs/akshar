//! Pure-Rust, zero-I/O, `wasm32`-compatible Nepali Romanized -> Unicode Devanagari
//! transliterator. Existing Devanagari Unicode passes through untouched so users can
//! freely mix Romanized typing and direct Unicode input/paste.

#[cfg(test)]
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
#[cfg(test)]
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
    // Fast-path: hoist uppercase check once so lowercase sentences skip per-char folding completely.
    let may_have_upper = input.bytes().any(|b| b.is_ascii_uppercase());

    while !rest.is_empty() {
        let b0 = rest.as_bytes()[0];
        let ch = if b0 < 128 {
            b0 as char
        } else {
            rest.chars().next().unwrap()
        };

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
            let next_is_digit_or_ws =
                next_ch.is_some_and(|c| c.is_ascii_digit() || c.is_whitespace());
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
        // on a 4-byte stack array (longest Romanized sequence is 3 bytes), avoiding heap allocations.
        let mut folded_buf = [0u8; 4];
        let working = if may_have_upper {
            fold_non_itrans_upper(rest.as_bytes(), &mut folded_buf)
        } else {
            rest.as_bytes()
        };

        // Try consonant cluster + optional following vowel
        if let Some((cons_len, cons_dev)) = match_consonant(working) {
            out.push_str(cons_dev);
            rest = &rest[cons_len..];

            let mut next_buf = [0u8; 4];
            let next_working = if may_have_upper {
                fold_non_itrans_upper(rest.as_bytes(), &mut next_buf)
            } else {
                rest.as_bytes()
            };
            if let Some((v_len, _, matra)) = match_vowel(next_working) {
                out.push_str(matra);
                rest = &rest[v_len..];
            } else if match_consonant(next_working).is_some() {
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

/// Byte lookup table folding non-ITRANS uppercase ASCII letters
/// (`B,C,E,F,G,J,K,L,O,P,Q,V,W,X,Y,Z`) to lowercase while preserving case-sensitive
/// ITRANS letters (`A,D,H,I,M,N,R,S,T,U`).
const FOLD_NON_ITRANS: [u8; 128] = {
    let mut table = [0u8; 128];
    let mut i = 0;
    while i < 128 {
        table[i] = i as u8;
        i += 1;
    }
    let fold = b"BCEFGJKLOPQVWXYZ";
    let mut j = 0;
    while j < fold.len() {
        let b = fold[j];
        table[b as usize] = b + 32;
        j += 1;
    }
    table
};

#[inline]
fn fold_byte(b: u8) -> u8 {
    if b < 128 {
        FOLD_NON_ITRANS[b as usize]
    } else {
        b
    }
}

#[inline]
fn fold_non_itrans_upper<'a>(s: &'a [u8], buf: &'a mut [u8; 4]) -> &'a [u8] {
    let copy_len = s.len().min(4);
    let mut changed = false;
    for i in 0..copy_len {
        let raw = s[i];
        let folded = fold_byte(raw);
        buf[i] = folded;
        changed |= folded != raw;
    }
    if changed {
        &buf[..copy_len]
    } else {
        s
    }
}

#[inline]
fn match_consonant(s: &[u8]) -> Option<(usize, &'static str)> {
    let b0 = *s.first()?;
    let b1 = s.get(1).copied();
    let b2 = s.get(2).copied();
    match b0 {
        b'k' => match (b1, b2) {
            (Some(b's'), Some(b'h')) => Some((3, "क्ष")),
            (Some(b'h'), _) => Some((2, "ख")),
            _ => Some((1, "क")),
        },
        b'c' => match (b1, b2) {
            (Some(b'h'), Some(b'h')) => Some((3, "छ")),
            (Some(b'c'), Some(b'h')) => Some((3, "च्छ")),
            (Some(b'h'), _) => Some((2, "च")),
            _ => Some((1, "च")),
        },
        b'n' => match (b1, b2) {
            (Some(b'g'), Some(b'h')) => Some((3, "ङ्घ")),
            (Some(b'g'), Some(b'g')) => Some((3, "ङ्ग")),
            _ => Some((1, "न")),
        },
        b's' => match (b1, b2) {
            (Some(b'h'), Some(b'r')) => Some((3, "श्र")),
            (Some(b'h'), _) => Some((2, "श")),
            _ => Some((1, "स")),
        },
        b'g' => match b1 {
            Some(b'y') => Some((2, "ज्ञ")),
            Some(b'h') => Some((2, "घ")),
            _ => Some((1, "ग")),
        },
        b't' => match b1 {
            Some(b'r') => Some((2, "त्र")),
            Some(b'h') => Some((2, "थ")),
            _ => Some((1, "त")),
        },
        b'N' => match b1 {
            Some(b'g') => Some((2, "ङ")),
            _ => Some((1, "ण")),
        },
        b'j' => match b1 {
            Some(b'h') => Some((2, "झ")),
            _ => Some((1, "ज")),
        },
        b'y' => match b1 {
            Some(b'n') => Some((2, "ञ")),
            _ => Some((1, "य")),
        },
        b'T' => match b1 {
            Some(b'h') => Some((2, "ठ")),
            _ => Some((1, "ट")),
        },
        b'D' => match b1 {
            Some(b'h') => Some((2, "ढ")),
            _ => Some((1, "ड")),
        },
        b'd' => match b1 {
            Some(b'h') => Some((2, "ध")),
            _ => Some((1, "द")),
        },
        b'p' => match b1 {
            Some(b'h') => Some((2, "फ")),
            _ => Some((1, "प")),
        },
        b'b' => match b1 {
            Some(b'h') => Some((2, "भ")),
            _ => Some((1, "ब")),
        },
        b'S' => match b1 {
            Some(b'h') => Some((2, "ष")),
            _ => Some((1, "ष")),
        },
        b'z' => Some((1, "ज")),
        b'f' => Some((1, "फ")),
        b'm' => Some((1, "म")),
        b'r' => Some((1, "र")),
        b'l' => Some((1, "ल")),
        b'v' | b'w' => Some((1, "व")),
        b'h' => Some((1, "ह")),
        b'q' => Some((1, "क")),
        b'x' => Some((1, "क्ष")),
        _ => None,
    }
}

#[inline]
fn match_vowel(s: &[u8]) -> Option<(usize, &'static str, &'static str)> {
    let b0 = *s.first()?;
    let b1 = s.get(1).copied();
    let b2 = s.get(2).copied();
    match b0 {
        b'r' if b1 == Some(b'r') && b2 == Some(b'i') => Some((3, "ऋ", "ृ")),
        b'a' => match b1 {
            Some(b'a') => Some((2, "आ", "ा")),
            Some(b'i') => Some((2, "ऐ", "ै")),
            Some(b'u') => Some((2, "औ", "ौ")),
            _ => Some((1, "अ", "")),
        },
        b'i' => match b1 {
            Some(b'i') => Some((2, "ई", "ी")),
            _ => Some((1, "इ", "ि")),
        },
        b'e' => match b1 {
            Some(b'e') => Some((2, "ई", "ी")),
            _ => Some((1, "ए", "े")),
        },
        b'u' => match b1 {
            Some(b'u') => Some((2, "ऊ", "ू")),
            _ => Some((1, "उ", "ु")),
        },
        b'o' => match b1 {
            Some(b'o') => Some((2, "ऊ", "ू")),
            Some(b'u') => Some((2, "औ", "ौ")),
            _ => Some((1, "ओ", "ो")),
        },
        b'A' => Some((1, "आ", "ा")),
        b'I' => Some((1, "ई", "ी")),
        b'U' => Some((1, "ऊ", "ू")),
        b'R' => Some((1, "ऋ", "ृ")),
        _ => None,
    }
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

    #[test]
    fn fast_matchers_match_reference_tables_exhaustively() {
        let ref_consonant = |s: &str| {
            CONSONANTS
                .iter()
                .find(|&&(rom, _)| s.starts_with(rom))
                .map(|&(rom, dev)| (rom.len(), dev))
        };
        let ref_vowel = |s: &str| {
            VOWELS
                .iter()
                .find(|&&(rom, _, _)| s.starts_with(rom))
                .map(|&(rom, indep, matra)| (rom.len(), indep, matra))
        };

        let alphabet = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ01.";
        let mut buf = [0u8; 3];
        for &a in alphabet {
            buf[0] = a;
            let s1 = std::str::from_utf8(&buf[..1]).unwrap();
            assert_eq!(match_consonant(s1.as_bytes()), ref_consonant(s1));
            assert_eq!(match_vowel(s1.as_bytes()), ref_vowel(s1));
            for &b in alphabet {
                buf[1] = b;
                let s2 = std::str::from_utf8(&buf[..2]).unwrap();
                assert_eq!(match_consonant(s2.as_bytes()), ref_consonant(s2));
                assert_eq!(match_vowel(s2.as_bytes()), ref_vowel(s2));
            }
        }
        // Also verify all 3-char entries + uppercase Unicode adjacency edge case
        for &(rom, _) in CONSONANTS {
            assert_eq!(match_consonant(rom.as_bytes()), ref_consonant(rom));
        }
        for &(rom, _, _) in VOWELS {
            assert_eq!(match_vowel(rom.as_bytes()), ref_vowel(rom));
        }
        assert_eq!(romanized_to_devanagari("Kनेपाल"), "कनेपाल");
        assert_eq!(romanized_to_devanagari("Kshatriya"), "क्षत्रिय");
    }

    #[test]
    fn issue38_uppercase_lookahead_folds_non_itrans_letters() {
        assert_eq!(romanized_to_devanagari("KE"), "के");
        assert_eq!(romanized_to_devanagari("KO"), "को");
        assert_eq!(romanized_to_devanagari("KEE"), "की");
        assert_eq!(romanized_to_devanagari("KOO"), "कू");
        assert_eq!(romanized_to_devanagari("KPa"), "क्प");
        assert_eq!(romanized_to_devanagari("kE"), "के");
        assert_eq!(romanized_to_devanagari("kO"), "को");
        assert_eq!(romanized_to_devanagari("kPa"), "क्प");
        assert_eq!(romanized_to_devanagari("nePaaL"), "नेपाल");
        assert_eq!(romanized_to_devanagari("PEEP"), "पीप");
        // Verify ITRANS uppercase letters remain case-sensitive
        assert_eq!(romanized_to_devanagari("kA"), "का");
        assert_eq!(romanized_to_devanagari("kI"), "की");
        assert_eq!(romanized_to_devanagari("kU"), "कू");
        assert_eq!(romanized_to_devanagari("kR"), "कृ");
        assert_eq!(romanized_to_devanagari("saMvidhaan"), "संविधान");
    }
}
