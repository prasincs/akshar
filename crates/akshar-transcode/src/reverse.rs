//! Pure-Rust, zero-I/O, `wasm32`-compatible reverse Unicode Devanagari -> Legacy Preeti TTF encoder.
//! Used by Original-TTF PDF export (`?format=original-ttf-pdf`) and legacy Preeti text export
//! so rewritten Unicode Devanagari renders with the exact original Preeti TrueType glyph outlines.

/// Encode a Unicode Devanagari string into Legacy Preeti keystrokes/codepoints.
///
/// - Reorders logical `ि` (`U+093F`) to visual prefix `'l'` before the base consonant cluster.
/// - Reorders logical Reph (`र` + `्`) to visual suffix `'{'` after the base cluster + matras.
/// - Preserves whitespace verbatim. Non-Devanagari ASCII letters are left untouched ONLY if
///   the caller splits script runs first (call this on Devanagari runs).
pub fn unicode_to_preeti(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let len = chars.len();
    let mut i = 0usize;

    while i < len {
        let ch = chars[i];

        // Whitespace passes through verbatim
        if ch.is_whitespace() {
            out.push(ch);
            i += 1;
            continue;
        }

        // Devanagari numerals `०-९` -> Preeti keys `) ! @ # $ % ^ & * (`
        if ('०'..='९').contains(&ch) {
            let p = match ch {
                '०' => ')',
                '१' => '!',
                '२' => '@',
                '३' => '#',
                '४' => '$',
                '५' => '%',
                '६' => '^',
                '७' => '&',
                '८' => '*',
                '९' => '(',
                _ => ch,
            };
            out.push(p);
            i += 1;
            continue;
        }

        // Punctuation mapped to Preeti font slots
        match ch {
            '।' => {
                out.push('.');
                i += 1;
                continue;
            }
            '.' => {
                out.push('=');
                i += 1;
                continue;
            }
            '(' => {
                out.push('-');
                i += 1;
                continue;
            }
            ')' => {
                out.push('_');
                i += 1;
                continue;
            }
            '?' => {
                out.push('<');
                i += 1;
                continue;
            }
            ':' => {
                out.push('M');
                i += 1;
                continue;
            }
            '/' => {
                out.push('÷');
                i += 1;
                continue;
            }
            ',' | '–' | '—' | '-' => {
                out.push(ch);
                i += 1;
                continue;
            }
            _ => {}
        }

        // Independent vowels
        if let Some(v) = map_independent_vowel(ch) {
            out.push_str(v);
            i += 1;
            continue;
        }

        // Check for syllable starting with Reph (`र` + `्` followed by a consonant, not `र`+`्`+ZWJ)
        let mut has_reph = false;
        if ch == 'र'
            && i + 2 < len
            && chars[i + 1] == '\u{094D}'
            && is_dev_consonant(chars[i + 2])
        {
            has_reph = true;
            i += 2;
        }

        // If at a consonant, parse a complete Devanagari syllable:
        //   (C + ्)* C [matras/modifiers]*
        if i < len && is_dev_consonant(chars[i]) {
            let mut cluster_preeti = String::new();
            let mut has_short_i = false;
            let mut trailing_matras = String::new();
            let mut trailing_modifiers = String::new();

            // Consume consonant cluster
            loop {
                // 1. Check multi-char special conjuncts first
                if let Some((consumed, mapped)) = match_special_conjunct(&chars[i..]) {
                    cluster_preeti.push_str(mapped);
                    i += consumed;
                    // If followed by `्` + another consonant, keep going
                    if i + 1 < len && chars[i] == '\u{094D}' && is_dev_consonant(chars[i + 1]) {
                        // Add explicit halant if conjunct doesn't end in halant
                        cluster_preeti.push('\\');
                        i += 1;
                        continue;
                    }
                    break;
                }

                let c = chars[i];
                // Special `रु` / `रू`
                if c == 'र' && i + 1 < len && (chars[i + 1] == 'ु' || chars[i + 1] == 'ू') {
                    cluster_preeti.push(if chars[i + 1] == 'ु' { '?' } else { '¿' });
                    i += 2;
                    break;
                }

                // Check for `C + ् + र` (subjoined ra: `प्र` -> `k|`, `ट्र` -> `6«`)
                if i + 2 < len
                    && chars[i + 1] == '\u{094D}'
                    && chars[i + 2] == 'र'
                    && let Some(full) = map_full_consonant(c)
                {
                    cluster_preeti.push_str(full);
                    if matches!(c, 'ट' | 'ठ' | 'ड' | 'ढ') {
                        cluster_preeti.push('«');
                    } else {
                        cluster_preeti.push('|');
                    }
                    i += 3;
                    // Could still be followed by `्` + consonant
                    if i + 1 < len && chars[i] == '\u{094D}' && is_dev_consonant(chars[i + 1]) {
                        cluster_preeti.push('\\');
                        i += 1;
                        continue;
                    }
                    break;
                }

                // Check for half-consonant (`C + ्` followed by another consonant)
                if i + 2 < len && chars[i + 1] == '\u{094D}' && is_dev_consonant(chars[i + 2]) {
                    if let Some(half) = map_half_consonant(c) {
                        cluster_preeti.push_str(half);
                    } else if let Some(full) = map_full_consonant(c) {
                        cluster_preeti.push_str(full);
                        cluster_preeti.push('\\');
                    }
                    i += 2;
                    continue;
                }

                // Base (final) consonant in the cluster
                if let Some(full) = map_full_consonant(c) {
                    cluster_preeti.push_str(full);
                } else {
                    cluster_preeti.push(c);
                }
                i += 1;

                // Word-final explicit halant (`लिखितम्`)
                if i < len && chars[i] == '\u{094D}' {
                    cluster_preeti.push('\\');
                    i += 1;
                }
                break;
            }

            // Consume dependent vowel signs & nasal/visarga modifiers attached to this syllable
            while i < len {
                match chars[i] {
                    'ि' => {
                        has_short_i = true;
                        i += 1;
                    }
                    'ा' => {
                        trailing_matras.push('f');
                        i += 1;
                    }
                    'ी' => {
                        trailing_matras.push('L');
                        i += 1;
                    }
                    'ु' => {
                        trailing_matras.push('\'');
                        i += 1;
                    }
                    'ू' => {
                        trailing_matras.push('"');
                        i += 1;
                    }
                    'ृ' => {
                        trailing_matras.push('[');
                        i += 1;
                    }
                    'े' => {
                        trailing_matras.push(']');
                        i += 1;
                    }
                    'ै' => {
                        trailing_matras.push('}');
                        i += 1;
                    }
                    'ो' => {
                        trailing_matras.push_str("f]");
                        i += 1;
                    }
                    'ौ' => {
                        trailing_matras.push_str("f}");
                        i += 1;
                    }
                    'ं' => {
                        trailing_modifiers.push('+');
                        i += 1;
                    }
                    'ँ' => {
                        trailing_modifiers.push('F');
                        i += 1;
                    }
                    'ः' => {
                        trailing_modifiers.push('M');
                        i += 1;
                    }
                    _ => break,
                }
            }

            // Assemble visual Preeti order: [l] + cluster + matras + [{] + modifiers
            if has_short_i {
                out.push('l');
            }
            out.push_str(&cluster_preeti);
            out.push_str(&trailing_matras);
            if has_reph {
                out.push('{');
            }
            out.push_str(&trailing_modifiers);
            continue;
        }

        // Standalone modifiers/signs or fallback characters
        match ch {
            'ं' => out.push('+'),
            'ँ' => out.push('F'),
            'ः' => out.push('M'),
            '्' => out.push('\\'),
            other => out.push(other),
        }
        i += 1;
    }

    out
}

fn is_dev_consonant(c: char) -> bool {
    ('\u{0915}'..='\u{0939}').contains(&c)
}

fn map_independent_vowel(c: char) -> Option<&'static str> {
    match c {
        'अ' => Some("c"),
        'आ' => Some("cf"),
        'इ' => Some("O"),
        'ई' => Some("O{"),
        'उ' => Some("p"),
        'ऊ' => Some("pm"),
        'ऋ' => Some("C"),
        'ए' => Some("P"),
        'ऐ' => Some("P]"),
        'ओ' => Some("cf]"),
        'औ' => Some("cf}"),
        _ => None,
    }
}

fn match_special_conjunct(slice: &[char]) -> Option<(usize, &'static str)> {
    if slice.len() >= 3 && slice[1] == '\u{094D}' {
        let is_half_next = slice.len() >= 4 && slice[3] == '\u{094D}';
        match (slice[0], slice[2]) {
            ('क', 'ष') => {
                if is_half_next && slice.len() >= 5 && is_dev_consonant(slice[4]) {
                    return Some((4, "I"));
                }
                return Some((3, "If"));
            }
            ('त', 'र') => return Some((3, "q")),
            ('ज', 'ञ') => return Some((3, "1")),
            ('श', 'र') => return Some((3, ">")),
            ('त', 'त') => return Some((3, "Q")),
            ('द', 'य') => return Some((3, "B")),
            ('द', 'ध') => return Some((3, "4")),
            ('द', 'द') => return Some((3, "2")),
            ('ट', 'ट') => return Some((3, "§")),
            ('ङ', 'ग') => return Some((3, "Ë")),
            ('ङ', 'घ') => return Some((3, "‹")),
            ('द', 'व') => return Some((3, "b\\j")),
            _ => {}
        }
    }
    None
}

fn map_half_consonant(c: char) -> Option<&'static str> {
    match c {
        'क' => Some("S"),
        'ख' => Some("V"),
        'ग' => Some("U"),
        'च' => Some("R"),
        'ज' => Some("H"),
        'ञ' => Some("~"),
        'ण' => Some("0"),
        'त' => Some("T"),
        'थ' => Some("Y"),
        'ध' => Some("W"),
        'न' => Some("G"),
        'प' => Some("K"),
        'फ' => Some("ˆ"),
        'ब' => Some("A"),
        'भ' => Some("E"),
        'म' => Some("D"),
        'ल' => Some("N"),
        'व' => Some("J"),
        'श' => Some("Z"),
        'ष' => Some("i"),
        'स' => Some(":"),
        'ह' => Some("X"),
        _ => None,
    }
}

fn map_full_consonant(c: char) -> Option<&'static str> {
    match c {
        'क' => Some("s"),
        'ख' => Some("v"),
        'ग' => Some("u"),
        'घ' => Some("3"),
        'ङ' => Some("ª"),
        'च' => Some("r"),
        'छ' => Some("5"),
        'ज' => Some("h"),
        'झ' => Some("em"),
        'ञ' => Some("`"),
        'ट' => Some("6"),
        'ठ' => Some("7"),
        'ड' => Some("8"),
        'ढ' => Some("9"),
        'ण' => Some("0f"),
        'त' => Some("t"),
        'थ' => Some("y"),
        'द' => Some("b"),
        'ध' => Some("w"),
        'न' => Some("g"),
        'प' => Some("k"),
        'फ' => Some("km"),
        'ब' => Some("a"),
        'भ' => Some("e"),
        'म' => Some("d"),
        'य' => Some("o"),
        'र' => Some("/"),
        'ल' => Some("n"),
        'व' => Some("j"),
        'श' => Some("z"),
        'ष' => Some("if"),
        'स' => Some(";"),
        'ह' => Some("x"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcode;
    use akshar_types::LegacyFont;

    #[test]
    fn roundtrips_nepali_legal_clauses_via_preeti() {
        let cases = [
            "नेपाल सरकार",
            "राम बहादुर थापा",
            "सीता देवी शर्मा",
            "अग्रिम प्रशासन सम्मान गौरव",
            "संयुक्त आवास भवन",
            "कार्यालय दर्ता निर्माण",
            "शर्तहरू स्वीकृति बिक्री",
            "लिखितम् अपार्टमेन्ट",
            "रजिष्ट्रेशन कार्यान्वयन",
            "मिति २०८१/०४/१५",
        ];
        for expected in cases {
            let preeti = unicode_to_preeti(expected);
            let back = transcode(&preeti, LegacyFont::Preeti);
            assert_eq!(back, expected, "round-trip failed: preeti={preeti:?}");
        }
    }
}
