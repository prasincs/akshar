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
    // Fast-path: keep plain `chars().collect()` when input contains no nukta/precomposed UTF-8 sequences
    // (`U+093C` = `E0 A4 BC`, `U+0958..=U+095F` = `E0 A5 98..=9F`).
    let has_nukta = input.as_bytes().windows(3).any(|w| {
        w[0] == 0xE0
            && ((w[1] == 0xA4 && w[2] == 0xBC)
                || (w[1] == 0xA5 && (0x98..=0x9F).contains(&w[2])))
    });
    let chars: Vec<char> = if has_nukta {
        input
            .chars()
            .filter_map(|c| match c {
                // Preeti has no nukta glyph: strip combining nukta and normalize precomposed forms.
                '\u{093C}' => None,
                '\u{0958}' => Some('क'),
                '\u{0959}' => Some('ख'),
                '\u{095A}' => Some('ग'),
                '\u{095B}' => Some('ज'),
                '\u{095C}' => Some('ड'),
                '\u{095D}' => Some('ढ'),
                '\u{095E}' => Some('फ'),
                '\u{095F}' => Some('य'),
                other => Some(other),
            })
            .collect()
    } else {
        input.chars().collect()
    };
    let len = chars.len();
    let mut i = 0usize;
    // Reuse syllable scratch buffers across the entire document to eliminate ~3 heap allocs/syllable.
    let mut cluster_preeti = String::with_capacity(16);
    let mut trailing_matras = String::with_capacity(8);
    let mut trailing_modifiers = String::with_capacity(8);

    while i < len {
        let ch = chars[i];

        // Strip standalone ZWJ / ZWNJ so they never leak into Preeti output
        if matches!(ch, '\u{200D}' | '\u{200C}') {
            i += 1;
            continue;
        }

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
            cluster_preeti.clear();
            let mut has_short_i = false;
            trailing_matras.clear();
            trailing_modifiers.clear();

            // Consume consonant cluster
            loop {
                // 1. Check multi-char special conjuncts first
                if let Some((consumed, mapped)) = match_special_conjunct(&chars[i..]) {
                    cluster_preeti.push_str(mapped);
                    i += consumed;
                    // `क्ष्` (`consumed == 4`, `"I"`) already consumed its trailing halant and
                    // represents a half-form, so continue directly into the following consonant.
                    if mapped == "I" {
                        continue;
                    }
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
                // Eyelash-ra (`र` + `्` + ZWJ/ZWNJ, e.g. `गर्‍यो`): emit explicit halant `/\`
                // without leaking raw U+200D/U+200C into Preeti.
                if c == 'र'
                    && i + 2 < len
                    && chars[i + 1] == '\u{094D}'
                    && matches!(chars[i + 2], '\u{200D}' | '\u{200C}')
                {
                    cluster_preeti.push_str("/\\");
                    i += 3;
                    break;
                }

                // Explicit halant forced by ZWNJ (`C + ् + U+200C`): prevent ligature/half-form.
                if i + 2 < len && chars[i + 1] == '\u{094D}' && chars[i + 2] == '\u{200C}' {
                    if let Some(full) = map_full_consonant(c) {
                        cluster_preeti.push_str(full);
                    } else {
                        cluster_preeti.push(c);
                    }
                    cluster_preeti.push('\\');
                    i += 3;
                    break;
                }

                // Half-form forced by ZWJ (`C + ् + U+200D`): emit half-consonant if followed by
                // another consonant, otherwise explicit halant, and consume the ZWJ cleanly.
                if i + 2 < len && chars[i + 1] == '\u{094D}' && chars[i + 2] == '\u{200D}' {
                    if i + 3 < len && is_dev_consonant(chars[i + 3]) {
                        if let Some(half) = map_half_consonant(c) {
                            cluster_preeti.push_str(half);
                        } else if let Some(full) = map_full_consonant(c) {
                            cluster_preeti.push_str(full);
                            cluster_preeti.push('\\');
                        }
                        i += 3;
                        continue;
                    }
                    if let Some(full) = map_full_consonant(c) {
                        cluster_preeti.push_str(full);
                    } else {
                        cluster_preeti.push(c);
                    }
                    cluster_preeti.push('\\');
                    i += 3;
                    break;
                }

                // Special `रु` / `रू`
                if c == 'र' && i + 1 < len && (chars[i + 1] == 'ु' || chars[i + 1] == 'ू') {
                    cluster_preeti.push(if chars[i + 1] == 'ु' { '?' } else { '¿' });
                    i += 2;
                    break;
                }

                // Special `हृ` -> `Å`
                if c == 'ह' && i + 1 < len && chars[i + 1] == 'ृ' {
                    cluster_preeti.push('Å');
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
            ('क', 'र') => return Some((3, "qm")),
            ('द', 'र') => return Some((3, "›")),
            ('न', 'न') => return Some((3, "Ì")),
            ('द', 'म') => return Some((3, "ß")),
            ('ड', 'ड') => return Some((3, "•")),
            ('ठ', 'ठ') => return Some((3, "¶")),
            ('ट', 'ठ') => return Some((3, "Ý")),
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

    #[test]
    fn roundtrips_missing_preeti_conjunct_ligatures() {
        let ligature_checks = [
            ("क्र", "qm"),
            ("द्र", "›"),
            ("हृ", "Å"),
            ("न्न", "Ì"),
            ("द्म", "ß"),
            ("ड्ड", "•"),
            ("ठ्ठ", "¶"),
            ("ट्ठ", "Ý"),
        ];
        for (unicode, expected_preeti) in ligature_checks {
            let encoded = unicode_to_preeti(unicode);
            assert_eq!(
                encoded, expected_preeti,
                "expected ligature {expected_preeti:?} for {unicode:?}, got {encoded:?}"
            );
            assert_eq!(
                transcode(&encoded, LegacyFont::Preeti),
                unicode,
                "round-trip failed for ligature {unicode:?}"
            );
        }

        let words = [
            "बिक्री",
            "क्रम",
            "क्रोध",
            "क्रिया",
            "द्रव्य",
            "केन्द्र",
            "मुद्रा",
            "हृदय",
            "सुहृद",
            "अन्न",
            "उन्नति",
            "सम्पन्न",
            "पद्म",
            "पद्मा",
            "अड्डा",
            "गड्डी",
            "पठ्ठो",
            "चिट्ठा",
            "लट्ठ",
        ];
        for word in words {
            let encoded = unicode_to_preeti(word);
            let decoded = transcode(&encoded, LegacyFont::Preeti);
            assert_eq!(decoded, word, "round-trip failed for {word:?}: preeti={encoded:?}");
        }
    }

    #[test]
    fn handles_zwj_zwnj_and_eyelash_ra_without_leaking_joiners() {
        let eyelash_words = [
            ("गर्\u{200D}यो", "गर्यो"),
            ("पर्\u{200D}यो", "पर्यो"),
            ("भर्\u{200D}यो", "भर्यो"),
            ("गर्\u{200D}यौं", "गर्यौं"),
            ("भर्\u{200D}याङ", "भर्याङ"),
        ];
        for (input, expected_roundtrip) in eyelash_words {
            let preeti = unicode_to_preeti(input);
            assert!(
                !preeti.contains('\u{200D}') && !preeti.contains('\u{200C}'),
                "ZWJ/ZWNJ leaked into Preeti for {input:?}: {preeti:?}"
            );
            assert!(
                preeti.contains("/\\"),
                "eyelash-ra should emit explicit halant /\\ (not top reph) for {input:?}: {preeti:?}"
            );
            assert_eq!(
                transcode(&preeti, LegacyFont::Preeti),
                expected_roundtrip,
                "eyelash-ra round-trip failed for {input:?}: preeti={preeti:?}"
            );
        }

        // ZWNJ explicit halant (`क्‌ष`) and ZWJ half-form (`क्‍ष`) never leak joiners
        let zwnj_preeti = unicode_to_preeti("क्\u{200C}ष");
        assert!(!zwnj_preeti.contains('\u{200C}'));
        assert_eq!(zwnj_preeti, "s\\if");
        assert_eq!(transcode(&zwnj_preeti, LegacyFont::Preeti), "क्ष");

        let zwj_preeti = unicode_to_preeti("क्\u{200D}ष");
        assert!(!zwj_preeti.contains('\u{200D}'));
        assert_eq!(zwj_preeti, "Sif");
        assert_eq!(transcode(&zwj_preeti, LegacyFont::Preeti), "क्ष");
    }

    #[test]
    fn issue38_half_ksha_cluster_and_nukta_normalization() {
        // Half-`क्ष्` followed by a consonant keeps short-i prefix and trailing reph around the
        // entire conjunct cluster instead of breaking right after `I`.
        assert_eq!(unicode_to_preeti("क्ष्मि"), "lId");
        assert_eq!(unicode_to_preeti("र्क्ष्म"), "Id{");
        assert_eq!(unicode_to_preeti("क्ष्मा"), "Idf");
        assert_eq!(unicode_to_preeti("लक्ष्मी"), "nIdL");
        assert_eq!(transcode(&unicode_to_preeti("लक्ष्मी"), LegacyFont::Preeti), "लक्ष्मी");

        // Precomposed (U+0958..=U+095F) and decomposed (base + U+093C) nukta consonants never leak
        // raw Unicode into Preeti output.
        let nukta_cases = [
            ("क़ि", "कि"),
            ("क\u{093C}ि", "कि"),
            ("ख़बर", "खबर"),
            ("ग़ज़ल", "गजल"),
            ("ज़रूरी", "जरूरी"),
            ("सड़क", "सडक"),
            ("पढ़ाई", "पढाई"),
            ("फ़ैसला", "फैसला"),
            ("य़ा", "या"),
            ("फ\u{093C}्रांस", "फ्रांस"),
        ];
        for (input, base_expected) in nukta_cases {
            let preeti = unicode_to_preeti(input);
            assert!(
                !preeti.contains('\u{093C}')
                    && !preeti.chars().any(|c| ('\u{0958}'..='\u{095F}').contains(&c)),
                "nukta leaked into Preeti for {input:?}: {preeti:?}"
            );
            assert_eq!(
                preeti,
                unicode_to_preeti(base_expected),
                "nukta should normalize to base consonant for {input:?}"
            );
        }
    }
}
