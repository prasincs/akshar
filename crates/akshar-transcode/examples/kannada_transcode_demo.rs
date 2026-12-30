//! Synthetic Kannada transcoding demo (zero PII, zero I/O).
//!
//! Run with:
//! ```bash
//! cargo run -p akshar-transcode --example kannada_transcode_demo
//! ```

use akshar_transcode::{
    IssueSummary, KannadaCodec, KannadaFont, KannadaScript, LegacyText, ScriptCodec,
    convert_kannada_mixed, convert_kannada_to_unicode, has_kannada_unicode,
    looks_like_kannada_legacy,
};

fn main() {
    println!("=== Akshar Kannada Pilot — Transcode Demo (synthetic) ===\n");

    let samples: &[(&str, &str, KannadaFont)] = &[
        ("Vowel (ಅ)", "C", KannadaFont::Nudi),
        ("Consonant (ಕ)", "PÀ", KannadaFont::Nudi),
        ("Arkavattu read first (ಕರ್ಮ)", "PÀªÀÄð", KannadaFont::Nudi),
        ("Subscript and split sign (ಕನ್ನಡ ರಾಜ್ಯೋತ್ಸವ)", "PÀ£ÀßqÀ gÁeÉÆåÃvÀìªÀ", KannadaFont::Nudi),
        (
            "Native Unicode pass-through",
            "ಕರ್ನಾಟಕ ಸರ್ಕಾರ",
            KannadaFont::Unicode,
        ),
    ];

    for (label, input, font) in samples {
        let out = convert_kannada_to_unicode(input, *font);
        let decoded = KannadaCodec.convert(LegacyText::<KannadaScript>::new(input), *font);
        let issues = KannadaCodec.scan_issues(&decoded);
        println!(
            "- {label} [{}]: {:?} -> {:?} (has_kannada={}, looks_legacy={}, unmapped={})",
            font.label(),
            input,
            out,
            has_kannada_unicode(&out),
            looks_like_kannada_legacy(input),
            issues.issue_count()
        );
    }

    println!("\n--- Mixed English + Unicode + Legacy Nudi ---");
    let mixed = "Synthetic Notice No. 2026: ಕರ್ನಾಟಕ PÀªÀÄð";
    println!("Input : {mixed}");
    println!(
        "Output: {}",
        convert_kannada_mixed(mixed, KannadaFont::Nudi)
    );

    println!("\n--- Trait-based KannadaCodec ---");
    let decoded = KannadaCodec.convert(LegacyText::<KannadaScript>::new("PÀªÀÄð"), KannadaFont::Nudi);
    println!("Script mode  : {:?}", KannadaCodec.mode());
    println!("Decoded text : {decoded}");
    assert_eq!(decoded.as_str(), "ಕರ್ಮ");
}
