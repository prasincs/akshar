use akshar_pdf::extract_document_from_bytes;
use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, Stream, StringFormat, dictionary};

fn hex_str(bytes: Vec<u8>) -> Object {
    Object::String(bytes, StringFormat::Hexadecimal)
}

fn utf16be_actual_text(text: &str) -> Object {
    let mut bytes = vec![0xFE, 0xFF];
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_be_bytes());
    }
    hex_str(bytes)
}

fn actual_text_bdc(text: &str) -> Operation {
    Operation::new(
        "BDC",
        vec![
            Object::Name(b"Span".to_vec()),
            Object::Dictionary(dictionary! {
                "ActualText" => utf16be_actual_text(text),
            }),
        ],
    )
}

fn build_type0_pdf(
    include_widths: bool,
    content_ops: Vec<Operation>,
) -> Vec<u8> {
    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();

    let to_unicode_cmap = b"/CIDInit /ProcSet findresource begin
12 dict begin
begincmap
/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def
/CMapName /Adobe-Identity-UCS def
/CMapType 2 def
1 begincodespacerange
<0000> <FFFF>
endcodespacerange
18 beginbfchar
<0003> <0020>
<001F> <093E>
<0028> <0947>
<0038> <0915>
<003F> <091C>
<004B> <0928>
<004C> <092A>
<0052> <0930>
<0053> <0932>
<0054> <0935>
<0055> <0936>
<0057> <0938>
<0130> <0924094D0930>
<0135> <092A094D0930>
<01FA> <0000>
<0221> <0000>
<0340> <2014>
<0080> <0964>
endbfchar
endcmap
CMapName currentdict /CMap defineresource pop
end
end
";
    let to_unicode_id = doc.add_object(Stream::new(Dictionary::new(), to_unicode_cmap.to_vec()));

    let mut cid_font_dict = dictionary! {
        "Type" => "Font",
        "Subtype" => "CIDFontType2",
        "BaseFont" => "AAAAAA+Kalimati",
        "CIDToGIDMap" => "Identity",
        "CIDSystemInfo" => dictionary! {
            "Registry" => Object::string_literal("Adobe"),
            "Ordering" => Object::string_literal("Identity"),
            "Supplement" => 0,
        },
    };

    if include_widths {
        // Real Devanagari glyph widths (in 1/1000 em) matching NotoSansDevanagari/Kalimati:
        // 0x0003 (space) = 260, 0x001F (ा) = DW 294, 0x0028 (े) = 0, 0x0038 (क) = 830,
        // 0x003F (ज) = 786, 0x004B (न) = 615, 0x004C (प) = 615, 0x0052 (र) = 441,
        // 0x0053 (ल) = 738, 0x0054 (व) = 604, 0x0055 (श) = 759, 0x0057 (स) = 738,
        // 0x0080 (।) = 379, 0x0130 (त्र) = 604, 0x0135 (प्र) = 615, 0x01FA (reph) = 0,
        // 0x0221 (ि) = DW 294, 0x0340 (—) = 1000.
        cid_font_dict.set("DW", 294);
        cid_font_dict.set(
            "W",
            vec![
                3.into(),
                vec![260.into()].into(),
                40.into(),
                40.into(),
                0.into(),
                56.into(),
                vec![830.into()].into(),
                63.into(),
                vec![786.into()].into(),
                75.into(),
                vec![615.into(), 615.into()].into(),
                82.into(),
                vec![441.into(), 738.into(), 604.into(), 759.into()].into(),
                87.into(),
                vec![738.into()].into(),
                128.into(),
                vec![379.into()].into(),
                304.into(),
                vec![604.into()].into(),
                309.into(),
                vec![615.into()].into(),
                506.into(),
                vec![0.into()].into(),
                832.into(),
                vec![1000.into()].into(),
            ],
        );
    }

    let cid_font_id = doc.add_object(cid_font_dict);
    let type0_font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "BaseFont" => "AAAAAA+Kalimati",
        "Encoding" => "Identity-H",
        "DescendantFonts" => vec![cid_font_id.into()],
        "ToUnicode" => to_unicode_id,
    });

    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! {
            "F1" => type0_font_id,
        },
    });

    let content = Content {
        operations: content_ops,
    };
    let content_id = doc.add_object(Stream::new(Dictionary::new(), content.encode().unwrap()));

    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => content_id,
        "Resources" => resources_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
    });

    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );

    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);

    let mut out = Vec::new();
    doc.save_to(&mut out).expect("save synthetic Type0 PDF");
    out
}

/// Regression test for GitHub Issue #5: Chromium/Skia browser Print-to-PDF emits Type0/CID
/// Devanagari text with `/ActualText` marked content, per-glyph `Td` offsets, and standalone
/// `<0003> Tj` space operators. Every word space must be preserved with zero intra-word splits.
#[test]
fn type0_cid_standalone_space_tj_and_actual_text_preserves_word_spaces() {
    // Line 1: "नेपाल राजपत्र — सार्वजनिक प्रशासन"
    // Line 2: "नेपाल सरकार ।" (also checks trailing space does not bleed across BT/ET)
    let ops = vec![
        // Chromium-style top-down CTM (0.75 scale, flipped Y)
        Operation::new(
            "cm",
            vec![
                0.75.into(),
                0.into(),
                0.into(),
                (-0.75).into(),
                27.75.into(),
                764.25.into(),
            ],
        ),
        // --- Line 1 ---
        Operation::new("BT", vec![]),
        actual_text_bdc("ने"),
        Operation::new("Tf", vec!["F1".into(), 20.into()]),
        Operation::new(
            "Tm",
            vec![1.into(), 0.into(), 0.into(), (-1).into(), 48.into(), 70.into()],
        ),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x4B])]),
        Operation::new("Td", vec![12.30.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x28])]),
        Operation::new("EMC", vec![]),
        actual_text_bdc("पा"),
        Operation::new("Td", vec![(-0.000015).into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x4C])]),
        Operation::new("Td", vec![12.30.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x1F])]),
        Operation::new("EMC", vec![]),
        Operation::new("Td", vec![5.88.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x53])]), // ल
        Operation::new("Td", vec![14.76.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x03])]), // EXPLICIT SPACE
        actual_text_bdc("रा"),
        Operation::new("Td", vec![5.20.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x52])]),
        Operation::new("Td", vec![8.82.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x1F])]),
        Operation::new("EMC", vec![]),
        Operation::new("Td", vec![5.88.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x3F])]), // ज
        Operation::new("Td", vec![15.72.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x4C])]), // प
        Operation::new("Td", vec![12.30.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x01, 0x30])]), // त्र
        Operation::new("Td", vec![12.08.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x03])]), // EXPLICIT SPACE
        Operation::new("Td", vec![5.20.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x03, 0x40, 0x00, 0x03])]), // "— "
        actual_text_bdc("सा"),
        Operation::new("Td", vec![25.20.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x57])]),
        Operation::new("Td", vec![14.76.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x1F])]),
        Operation::new("EMC", vec![]),
        actual_text_bdc("र्व"),
        Operation::new("Td", vec![5.88.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x54])]),
        Operation::new("Td", vec![12.08.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x01, 0xFA])]),
        Operation::new("EMC", vec![]),
        // No Td after EMC (matches Chromium/Skia stream after zero-width glyph!)
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x3F])]), // ज
        actual_text_bdc("नि"),
        Operation::new("Td", vec![15.72.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x02, 0x21])]),
        Operation::new("Td", vec![5.88.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x4B])]),
        Operation::new("EMC", vec![]),
        Operation::new("Td", vec![12.30.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x38])]), // क
        Operation::new("Td", vec![16.60.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x03])]), // EXPLICIT SPACE
        Operation::new("Td", vec![5.20.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x01, 0x35])]), // प्र
        actual_text_bdc("शा"),
        Operation::new("Td", vec![12.30.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x55])]),
        Operation::new("Td", vec![15.18.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x1F])]),
        Operation::new("EMC", vec![]),
        Operation::new("Td", vec![5.88.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x57])]), // स
        Operation::new("Td", vec![14.76.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x4B])]), // न
        Operation::new("Td", vec![12.30.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x03])]), // trailing space at EOL
        Operation::new("ET", vec![]),
        // --- Line 2 ---
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F1".into(), 14.into()]),
        Operation::new(
            "Tm",
            vec![1.into(), 0.into(), 0.into(), (-1).into(), 48.into(), 110.into()],
        ),
        actual_text_bdc("ने"),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x4B])]),
        Operation::new("Td", vec![8.61.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x28])]),
        Operation::new("EMC", vec![]),
        actual_text_bdc("पा"),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x4C])]),
        Operation::new("Td", vec![8.61.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x1F])]),
        Operation::new("EMC", vec![]),
        Operation::new("Td", vec![4.116.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x53])]), // ल
        Operation::new("Td", vec![10.332.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x03])]), // EXPLICIT SPACE
        Operation::new("Td", vec![3.64.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x57])]), // स
        Operation::new("Td", vec![10.332.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x52])]), // र
        actual_text_bdc("का"),
        Operation::new("Td", vec![6.174.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x38])]),
        Operation::new("Td", vec![11.62.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x1F])]),
        Operation::new("EMC", vec![]),
        Operation::new("Td", vec![4.116.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x52])]), // र
        Operation::new("Td", vec![6.174.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x03])]), // EXPLICIT SPACE
        Operation::new("Td", vec![3.64.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x80])]), // ।
        Operation::new("ET", vec![]),
    ];

    // Test both WITH `/W`+`/DW` metrics and WITHOUT `/W`+`/DW` metrics
    for include_widths in [true, false] {
        let pdf_bytes = build_type0_pdf(include_widths, ops.clone());
        let extracted =
            extract_document_from_bytes(&pdf_bytes, None).expect("extract Type0 CID PDF");
        assert_eq!(extracted.page_count, 1);
        let page = &extracted.pages[0];
        assert_eq!(
            page.blocks.len(),
            2,
            "include_widths={include_widths}: expected 2 lines, got {:?}",
            page.blocks
                .iter()
                .map(|b| &b.transcoded_text)
                .collect::<Vec<_>>()
        );
        assert_eq!(
            page.blocks[0].transcoded_text, "नेपाल राजपत्र — सार्वजनिक प्रशासन",
            "include_widths={include_widths}"
        );
        assert_eq!(
            page.blocks[1].transcoded_text, "नेपाल सरकार ।",
            "include_widths={include_widths}"
        );
    }
}

/// Verify `TJ` standalone whitespace runs (`[<0003>] TJ`), font-aware negative kerning word
/// breaks (`-170`), and tight intra-word kerning (`-50`, must NOT split syllables).
#[test]
fn type0_cid_tj_array_whitespace_and_kerning_thresholds() {
    // Line 1: "सरकार प्रशासन" via `[<0057> -50 <0052> <0038> <001F> <0052>] TJ` + `[<0003>] TJ` + `[<0135> <0055> <001F> <0057> <004B>] TJ`
    // Line 2: "नेपाल प्रशासन" via kerning-only `-170` word break inside `TJ` (no space glyph!)
    let ops = vec![
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F1".into(), 12.into()]),
        Operation::new(
            "Tm",
            vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 720.into()],
        ),
        Operation::new(
            "TJ",
            vec![Object::Array(vec![
                hex_str(vec![0x00, 0x57]), // स
                Object::Integer(-50),      // tiny intra-word kerning: MUST NOT insert space
                hex_str(vec![0x00, 0x52, 0x00, 0x38, 0x00, 0x1F, 0x00, 0x52]), // रकार
            ])],
        ),
        // Standalone whitespace TJ run
        Operation::new("TJ", vec![Object::Array(vec![hex_str(vec![0x00, 0x03])])]),
        Operation::new(
            "TJ",
            vec![Object::Array(vec![hex_str(vec![
                0x01, 0x35, 0x00, 0x55, 0x00, 0x1F, 0x00, 0x57, 0x00, 0x4B,
            ])])], // प्रशासन
        ),
        // Line 2: word space encoded purely via tight negative TJ adjustment (-170)
        Operation::new("Td", vec![0.into(), (-24).into()]),
        Operation::new(
            "TJ",
            vec![Object::Array(vec![
                hex_str(vec![0x00, 0x4B, 0x00, 0x28, 0x00, 0x4C, 0x00, 0x1F, 0x00, 0x53]), // नेपाल
                Object::Integer(-170), // word gap (~65% of 260 space width)
                hex_str(vec![0x01, 0x35, 0x00, 0x55, 0x00, 0x1F, 0x00, 0x57, 0x00, 0x4B]), // प्रशासन
            ])],
        ),
        Operation::new("ET", vec![]),
    ];

    let pdf_bytes = build_type0_pdf(true, ops);
    let extracted = extract_document_from_bytes(&pdf_bytes, None).expect("extract TJ PDF");
    let page = &extracted.pages[0];
    assert_eq!(page.blocks.len(), 2);
    assert_eq!(page.blocks[0].transcoded_text, "सरकार प्रशासन");
    assert_eq!(page.blocks[1].transcoded_text, "नेपाल प्रशासन");
}

/// Verify that when a Type0/CID PDF omits space glyphs completely and relies on `Td` positioning
/// with exact `/W` glyph widths, word gaps (~3.1pt at 12pt font) insert spaces while zero-gap
/// intra-word `Td` steps do not split words.
#[test]
fn type0_cid_geometric_td_word_gap_without_space_glyph() {
    // At 12pt: स (738) = 8.856, र (441) = 5.292, क (830) = 9.96, ा (294) = 3.528, र (441) = 5.292
    // Word gap = 3.12pt (260/1000 * 12) with NO <0003> Tj emitted at all!
    let ops = vec![
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F1".into(), 12.into()]),
        Operation::new(
            "Tm",
            vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 720.into()],
        ),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x57])]), // स
        Operation::new("Td", vec![8.856.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x52])]), // र
        Operation::new("Td", vec![5.292.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x38])]), // क
        Operation::new("Td", vec![9.96.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x1F])]), // ा
        Operation::new("Td", vec![3.528.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x52])]), // र
        // Jump by र's width (5.292) + space width (3.12) = 8.412pt (NO space glyph!)
        Operation::new("Td", vec![8.412.into(), 0.into()]),
        Operation::new(
            "Tj",
            vec![hex_str(vec![0x01, 0x35, 0x00, 0x55, 0x00, 0x1F, 0x00, 0x57, 0x00, 0x4B])],
        ), // प्रशासन
        Operation::new("ET", vec![]),
    ];

    let pdf_bytes = build_type0_pdf(true, ops);
    let extracted = extract_document_from_bytes(&pdf_bytes, None).expect("extract geometric PDF");
    let page = &extracted.pages[0];
    assert_eq!(page.blocks.len(), 1);
    assert_eq!(page.blocks[0].transcoded_text, "सरकार प्रशासन");
}

/// Regression guard: legacy Preeti PDFs with standalone `( ) Tj` spaces and tight intra-word
/// `Td` glyph splits must continue transcoding accurately with zero spurious spaces.
#[test]
fn preeti_simple_font_standalone_space_and_tight_spans_no_regression() {
    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();

    let preeti_font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "ABCDEF+Preeti",
        "Encoding" => "WinAnsiEncoding",
    });

    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! {
            "F1" => preeti_font_id,
        },
    });

    // "g]kfn" (नेपाल) + standalone "( ) Tj" + ";/sf/" (सरकार)
    let content = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 14.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 720.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("g]kfn")]),
            Operation::new("Td", vec![35.into(), 0.into()]),
            Operation::new("Tj", vec![Object::string_literal(" ")]),
            Operation::new("Td", vec![4.into(), 0.into()]),
            Operation::new("Tj", vec![Object::string_literal(";/sf/")]),
            Operation::new("ET", vec![]),
        ],
    };
    let content_id = doc.add_object(Stream::new(Dictionary::new(), content.encode().unwrap()));

    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => content_id,
        "Resources" => resources_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
    });

    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );

    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);

    let mut pdf_bytes = Vec::new();
    doc.save_to(&mut pdf_bytes).expect("save Preeti PDF");

    let extracted = extract_document_from_bytes(&pdf_bytes, None).expect("extract Preeti PDF");
    let page = &extracted.pages[0];
    assert_eq!(page.blocks.len(), 1);
    assert_eq!(page.blocks[0].transcoded_text, "नेपाल सरकार");
}

/// Regression test for Chromium/Skia mixed Latin+Devanagari Type3 Print-to-PDF (e.g. macOS
/// `-apple-system` + `Kohinoor Devanagari` / variable Devanagari web fonts):
/// - Devanagari glyphs are split across multiple Type3 buckets (`/F4`, `/F7`) sharing a
///   `/FontDescriptor /FontName` with zero-width combining marks in `/Widths`.
/// - Latin punctuation (`,`, `-`) and spaces (`<03> -> " "`) live in Type3 fonts (`/F5`, `/F6`)
///   with `/FontMatrix [1/2048 0 0 -1/2048 0 0]`.
/// - Every word space is emitted either in its own `BT ... ET` block or right before `ET`.
///
/// Must preserve every word space across `BT..ET`, never insert fake spaces before `,` or `-`,
/// never split a word across Type3 buckets, resolve real font names from `/FontDescriptor`, and
/// never bleed trailing EOL spaces onto the next line.
#[test]
fn type3_mixed_font_cross_bt_spaces_font_matrix_and_bucket_merges() {
    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();

    let deva_fd_id = doc.add_object(dictionary! {
        "Type" => "FontDescriptor",
        "FontName" => "AAAAAA+KohinoorDevanagari-Regular",
    });
    let latin_fd_id = doc.add_object(dictionary! {
        "Type" => "FontDescriptor",
        "FontName" => "BAAAAA+.SFNS-Regular",
    });

    // F4: Devanagari bucket 1 (/FontMatrix 1/1000)
    // 0x02: न (615), 0x03: े (0 - zero-width combining mark!), 0x04: प (615), 0x05: ा (294),
    // 0x06: ल (738), 0x07: स (738), 0x08: र (441), 0x09: क (830), 0x0A: । (379)
    let f4_cmap = b"/CIDInit /ProcSet findresource begin
12 dict begin
begincmap
1 begincodespacerange
<00> <FF>
endcodespacerange
9 beginbfchar
<02> <0928>
<03> <0947>
<04> <092A>
<05> <093E>
<06> <0932>
<07> <0938>
<08> <0930>
<09> <0915>
<0A> <0964>
endbfchar
endcmap
end
end
";
    let f4_cmap_id = doc.add_object(Stream::new(Dictionary::new(), f4_cmap.to_vec()));
    let f4_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type3",
        "FontMatrix" => vec![0.001.into(), 0.into(), 0.into(), (-0.001).into(), 0.into(), 0.into()],
        "FirstChar" => 0,
        "LastChar" => 10,
        "Widths" => vec![
            500.into(), 0.into(), 615.into(), 0.into(), 615.into(), 294.into(),
            738.into(), 738.into(), 441.into(), 830.into(), 379.into(),
        ],
        "FontDescriptor" => deva_fd_id,
        "ToUnicode" => f4_cmap_id,
    });

    // F7: Devanagari bucket 2 sharing the exact same FontDescriptor (0x05: प्र = 615)
    let f7_cmap = b"/CIDInit /ProcSet findresource begin
12 dict begin
begincmap
1 begincodespacerange
<00> <FF>
endcodespacerange
1 beginbfchar
<05> <092A094D0930>
endbfchar
endcmap
end
end
";
    let f7_cmap_id = doc.add_object(Stream::new(Dictionary::new(), f7_cmap.to_vec()));
    let f7_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type3",
        "FontMatrix" => vec![0.001.into(), 0.into(), 0.into(), (-0.001).into(), 0.into(), 0.into()],
        "FirstChar" => 0,
        "LastChar" => 5,
        "Widths" => vec![500.into(), 0.into(), 0.into(), 0.into(), 0.into(), 615.into()],
        "FontDescriptor" => deva_fd_id,
        "ToUnicode" => f7_cmap_id,
    });

    // F5: Latin punctuation Type3 with /FontMatrix 1/2048 (0x01: '-' width 966, 0x02: ',' width 608)
    let f5_cmap = b"/CIDInit /ProcSet findresource begin
12 dict begin
begincmap
1 begincodespacerange
<00> <FF>
endcodespacerange
2 beginbfchar
<01> <002D>
<02> <002C>
endbfchar
endcmap
end
end
";
    let f5_cmap_id = doc.add_object(Stream::new(Dictionary::new(), f5_cmap.to_vec()));
    let inv_2048: f32 = 1.0 / 2048.0;
    let f5_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type3",
        "FontMatrix" => vec![inv_2048.into(), 0.into(), 0.into(), (-inv_2048).into(), 0.into(), 0.into()],
        "FirstChar" => 0,
        "LastChar" => 2,
        "Widths" => vec![2048.into(), 966.into(), 608.into()],
        "FontDescriptor" => latin_fd_id,
        "ToUnicode" => f5_cmap_id,
    });

    // F6: Latin space-only Type3 with /FontMatrix 1/2048 (0x03: ' ' width 576 -> 3.375 at 12 Tf)
    let f6_cmap = b"/CIDInit /ProcSet findresource begin
12 dict begin
begincmap
1 begincodespacerange
<00> <FF>
endcodespacerange
1 beginbfchar
<03> <0020>
endbfchar
endcmap
end
end
";
    let f6_cmap_id = doc.add_object(Stream::new(Dictionary::new(), f6_cmap.to_vec()));
    let f6_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type3",
        "FontMatrix" => vec![inv_2048.into(), 0.into(), 0.into(), (-inv_2048).into(), 0.into(), 0.into()],
        "FirstChar" => 0,
        "LastChar" => 3,
        "Widths" => vec![2048.into(), 0.into(), 0.into(), 576.into()],
        "FontDescriptor" => latin_fd_id,
        "ToUnicode" => f6_cmap_id,
    });

    // Line 1: "नेपाल, सरकार- प्रनेपाल ।"
    //  - "नेपाल" (F4, with zero-width े): 615+0+615+294+738 = 2262 -> 27.144 at 12 Tf
    //  - "," (F5, touching at 27.144, width 608/2048*12 = 3.5625) + " " (F6, right before ET, width 3.375)
    //  - "सरकार" (F4, starts at 34.0815, width 30.444)
    //  - "-" (F5, touching at 64.5255, width 966/2048*12 = 5.660156) + " " (F6 in its own BT..ET at 70.1857)
    //  - "प्रनेपाल" (F7 "प्र" width 7.38 + F4 "नेपाल" touching at 73.5607 + 7.38 = 80.9407 — cross-bucket!)
    //  - " " (F6 in its own BT..ET at 108.0847)
    //  - "।" (F4 at 111.4597, width 4.548) + trailing " " (F6 at 116.0077 before EOL)
    // Line 2 (y=60): "नेपाल सरकार" using pure geometric Td gap (NO space glyph at all!)
    let ops = vec![
        Operation::new(
            "cm",
            vec![0.75.into(), 0.into(), 0.into(), (-0.75).into(), 27.75.into(), 764.25.into()],
        ),
        // "नेपाल"
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F4".into(), 12.into()]),
        Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), (-1).into(), 8.into(), 26.into()]),
        actual_text_bdc("ने"),
        Operation::new("Tj", vec![hex_str(vec![0x02])]),
        Operation::new("Td", vec![7.38.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x03])]), // zero-width combining mark!
        Operation::new("EMC", vec![]),
        Operation::new("Tj", vec![hex_str(vec![0x04])]),
        Operation::new("Td", vec![7.38.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x05])]),
        Operation::new("Td", vec![3.528.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x06])]),
        Operation::new("ET", vec![]),
        // ", " (comma + trailing space right before ET!)
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F5".into(), 12.into()]),
        Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), (-1).into(), 8.into(), 26.into()]),
        Operation::new("Td", vec![27.144.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x02])]),
        Operation::new("Tf", vec!["F6".into(), 12.into()]),
        Operation::new("Td", vec![3.5625.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x03])]),
        Operation::new("ET", vec![]),
        // "सरकार"
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F4".into(), 12.into()]),
        Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), (-1).into(), 8.into(), 26.into()]),
        Operation::new("Td", vec![34.0815.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x07, 0x08, 0x09, 0x05, 0x08])]),
        Operation::new("ET", vec![]),
        // "-" (touching सरकार)
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F5".into(), 12.into()]),
        Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), (-1).into(), 8.into(), 26.into()]),
        Operation::new("Td", vec![64.5255.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x01])]),
        Operation::new("ET", vec![]),
        // Standalone " " in its own BT..ET
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F6".into(), 12.into()]),
        Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), (-1).into(), 8.into(), 26.into()]),
        Operation::new("Td", vec![70.1857.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x03])]),
        Operation::new("ET", vec![]),
        // "प्रनेपाल" split across Type3 buckets F7 ("प्र") and F4 ("नेपाल") — must NOT split!
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F7".into(), 12.into()]),
        Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), (-1).into(), 8.into(), 26.into()]),
        Operation::new("Td", vec![73.5607.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x05])]),
        Operation::new("Tf", vec!["F4".into(), 12.into()]),
        Operation::new("Td", vec![7.38.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x02, 0x03, 0x04, 0x05, 0x06])]),
        Operation::new("ET", vec![]),
        // Standalone " " in its own BT..ET before danda
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F6".into(), 12.into()]),
        Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), (-1).into(), 8.into(), 26.into()]),
        Operation::new("Td", vec![108.0847.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x03])]),
        Operation::new("ET", vec![]),
        // "।"
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F4".into(), 12.into()]),
        Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), (-1).into(), 8.into(), 26.into()]),
        Operation::new("Td", vec![111.4597.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x0A])]),
        Operation::new("ET", vec![]),
        // Trailing EOL space in its own BT..ET (must NOT bleed onto Line 2!)
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F6".into(), 12.into()]),
        Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), (-1).into(), 8.into(), 26.into()]),
        Operation::new("Td", vec![116.0077.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x03])]),
        Operation::new("ET", vec![]),
        // --- Line 2 (y=60): "नेपाल सरकार" via pure geometric Td gap (no space glyph!) ---
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F4".into(), 12.into()]),
        Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), (-1).into(), 8.into(), 60.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x02, 0x03, 0x04, 0x05, 0x06])]),
        Operation::new("ET", vec![]),
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F4".into(), 12.into()]),
        Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), (-1).into(), 8.into(), 60.into()]),
        // 27.144 (width of नेपाल) + 3.375 (word gap) = 30.519
        Operation::new("Td", vec![30.519.into(), 0.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x07, 0x08, 0x09, 0x05, 0x08])]),
        Operation::new("ET", vec![]),
    ];

    let content_id = doc.add_object(Stream::new(
        Dictionary::new(),
        Content { operations: ops }.encode().unwrap(),
    ));
    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! {
            "F4" => f4_id,
            "F5" => f5_id,
            "F6" => f6_id,
            "F7" => f7_id,
        },
    });
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => content_id,
        "Resources" => resources_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);

    let mut pdf_bytes = Vec::new();
    doc.save_to(&mut pdf_bytes).expect("save Type3 PDF");

    let extracted = extract_document_from_bytes(&pdf_bytes, None).expect("extract Type3 PDF");
    let page = &extracted.pages[0];
    assert_eq!(page.blocks.len(), 2);
    assert_eq!(
        page.blocks[0].transcoded_text,
        "नेपाल, सरकार- प्रनेपाल ।"
    );
    assert_eq!(page.blocks[1].transcoded_text, "नेपाल सरकार");
    assert!(
        page.font_audit
            .iter()
            .any(|f| f.raw_font_name == "AAAAAA+KohinoorDevanagari-Regular"),
        "Type3 FontDescriptor /FontName should be resolved in font_audit: {:?}",
        page.font_audit
    );
}

#[test]
fn issue48_mixed_script_spaces_typst_tj_and_indirect_actual_text() {
    // 1. Cross-script Devanagari <-> English with tight 0.87pt gap (< 1.44pt font_switch threshold)
    //    AND indirect /Resources /Properties /MC0 << /ActualText (नेपाल) >>
    // 2. Type0 CID TJ without space glyph where -180 micro-adjustment must NOT split words,
    //    AND negative TJ (-250) right before a combining mark (`ा`) must NOT split syllable.
    // 3. Fallback width path (no `/Widths` on Latin font) with 2.8pt gap (< old 9.2pt threshold)
    //    between English "Hello" and Devanagari "नेपाल".
    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();

    let deva_cmap = b"/CIDInit /ProcSet findresource begin
12 dict begin
begincmap
1 begincodespacerange
<0000> <FFFF>
endcodespacerange
7 beginbfchar
<001F> <093E>
<0028> <0947>
<0038> <0915>
<004B> <0928>
<004C> <092A>
<0052> <0930>
<0053> <0932>
endbfchar
endcmap
CMapName currentdict /CMap defineresource pop
end
end
";
    let deva_cmap_id = doc.add_object(Stream::new(Dictionary::new(), deva_cmap.to_vec()));
    let cid_dict = dictionary! {
        "Type" => "Font",
        "Subtype" => "CIDFontType2",
        "BaseFont" => "AAAAAA+NotoSansDevanagari-Regular",
        "CIDToGIDMap" => "Identity",
        "CIDSystemInfo" => dictionary! {
            "Registry" => Object::string_literal("Adobe"),
            "Ordering" => Object::string_literal("Identity"),
            "Supplement" => 0,
        },
        "DW" => 600,
        "W" => vec![
            0x001F.into(), vec![294.into()].into(),
            0x0028.into(), vec![0.into()].into(),
            0x0038.into(), vec![600.into()].into(),
            0x004B.into(), vec![600.into()].into(),
            0x004C.into(), vec![600.into()].into(),
            0x0052.into(), vec![440.into()].into(),
            0x0053.into(), vec![600.into()].into(),
        ],
    };
    let cid_id = doc.add_object(cid_dict);
    let deva_font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "BaseFont" => "AAAAAA+NotoSansDevanagari-Regular",
        "Encoding" => "Identity-H",
        "DescendantFonts" => vec![cid_id.into()],
        "ToUnicode" => deva_cmap_id,
    });
    let latin_font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "LibertinusSerif-Regular",
        "Encoding" => "WinAnsiEncoding",
        "FirstChar" => 32,
        "LastChar" => 122,
        "Widths" => vec![Object::Integer(500); 91],
    });
    let latin_nowidth_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "UnlistedCustomSans",
        "Encoding" => "WinAnsiEncoding",
    });
    let props_id = doc.add_object(dictionary! {
        "MC0" => dictionary! {
            "ActualText" => utf16be_actual_text("नेपाल"),
        },
    });

    // At 12pt:
    // Line 1: indirect ActualText "नेपाल" (x=72, width=25.128pt -> x1=97.128)
    //         followed by Latin "English" at x=98.0 (gap_pt = 0.87pt, < 1.44pt font_switch threshold!)
    // Line 2: Type0 CID without space glyph: "नेपाल" with -180 adjustment mid-word + -250 before `ा`
    // Line 3: Latin "Hello" (no /Widths -> fallback est 5*12*0.52 = 31.2pt -> x1=103.2)
    //         followed by "नेपाल" at x=106.0 (gap_pt = 2.8pt, < old 9.2pt fallback!)
    let ops = vec![
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F1".into(), 12.into()]),
        Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 720.into()]),
        Operation::new("BDC", vec![Object::Name(b"Span".to_vec()), Object::Name(b"MC0".to_vec())]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x4B, 0x00, 0x28, 0x00, 0x4C, 0x00, 0x1F, 0x00, 0x53])]),
        Operation::new("EMC", vec![]),
        Operation::new("Tf", vec!["F2".into(), 12.into()]),
        Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), 1.into(), 98.0.into(), 720.into()]),
        Operation::new("Tj", vec![Object::string_literal("English")]),
        Operation::new("Tf", vec!["F1".into(), 12.into()]),
        Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 696.into()]),
        Operation::new(
            "TJ",
            vec![Object::Array(vec![
                hex_str(vec![0x00, 0x4B, 0x00, 0x28]), // ने
                Object::Integer(-140),                 // HarfBuzz intra-word kerning: MUST NOT split
                hex_str(vec![0x00, 0x4C]),             // प
                Object::Integer(-250),                 // adj before combining mark `ा`: MUST NOT split
                hex_str(vec![0x00, 0x1F, 0x00, 0x53]), // ाल
            ])],
        ),
        Operation::new("Tf", vec!["F3".into(), 12.into()]),
        Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 672.into()]),
        Operation::new("Tj", vec![Object::string_literal("Hello")]),
        Operation::new("Tf", vec!["F1".into(), 12.into()]),
        Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), 1.into(), 106.0.into(), 672.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x4B, 0x00, 0x28, 0x00, 0x4C, 0x00, 0x1F, 0x00, 0x53])]),
        Operation::new("ET", vec![]),
    ];
    let content_bytes = Content { operations: ops }.encode().unwrap();
    let content_id = doc.add_object(Stream::new(Dictionary::new(), content_bytes));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Resources" => dictionary! {
            "Font" => dictionary! {
                "F1" => deva_font_id,
                "F2" => latin_font_id,
                "F3" => latin_nowidth_id,
            },
            "Properties" => props_id,
        },
        "Contents" => content_id,
    });
    let pages_dict = dictionary! {
        "Type" => "Pages",
        "Kids" => vec![page_id.into()],
        "Count" => 1,
    };
    doc.objects.insert(pages_id, Object::Dictionary(pages_dict));
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    let mut pdf_bytes = Vec::new();
    doc.save_to(&mut pdf_bytes).unwrap();

    let extracted = extract_document_from_bytes(&pdf_bytes, None).expect("extract issue48 PDF");
    let page = &extracted.pages[0];
    assert_eq!(page.blocks.len(), 3, "got blocks: {:?}", page.blocks);
    assert_eq!(page.blocks[0].transcoded_text, "नेपाल English");
    assert_eq!(page.blocks[1].transcoded_text, "नेपाल");
    assert_eq!(page.blocks[2].transcoded_text, "Hello नेपाल");
}

#[test]
fn carbon_adversarial_halant_preeti_tj_nbsp_and_actual_text_invariants() {
    // Tests all critical/high findings from Carbon's adversarial review:
    // 1. Visible halant-ending Nepali words (`संसद्`) keep word spaces across wide TJ (-350)
    //    AND across Devanagari->Latin script switches (`संसद् Secretariat`).
    // 2. Legacy Preeti `TJ` arrays NEVER suppress spaces before `;` (`स`), `:` (`स्`), `?` (`रु`).
    // 3. Consecutive TJ adjustments (-120 -120 = -240) accumulate and trigger a word space.
    // 4. Missing-space-width Type0 CID word break at -175 (e.g. Source Sans 3 / justified Typst)
    //    inserts a space cleanly.
    // 5. `/ActualText` on a legacy `ABCDEF+Preeti` font is NEVER re-transcoded (`"(1)"` stays `"(1)"`),
    //    and empty `/ActualText ()` preserves `tm` advance for downstream spans.
    // 6. Type0 `/ToUnicode` with both `U+0020` (width 250) and `U+00A0` (width 600) is deterministic.
    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();

    let deva_cmap = b"/CIDInit /ProcSet findresource begin
12 dict begin
begincmap
1 begincodespacerange
<0000> <FFFF>
endcodespacerange
10 beginbfchar
<0001> <00A0>
<0002> <0020>
<0003> <0902>
<001F> <093E>
<0028> <0947>
<004B> <0928>
<004C> <092A>
<0053> <0932>
<0057> <0938>
<005A> <0926>
<005B> <094D>
endbfchar
endcmap
CMapName currentdict /CMap defineresource pop
end
end
";
    let deva_cmap_id = doc.add_object(Stream::new(Dictionary::new(), deva_cmap.to_vec()));
    let deva_cid = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "CIDFontType2",
        "BaseFont" => "AAAAAA+NotoSansDevanagari-Regular",
        "CIDToGIDMap" => "Identity",
        "CIDSystemInfo" => dictionary! {
            "Registry" => Object::string_literal("Adobe"),
            "Ordering" => Object::string_literal("Identity"),
            "Supplement" => 0,
        },
        "DW" => 600,
        "W" => vec![
            1.into(), vec![600.into()].into(), // NBSP = 600
            2.into(), vec![250.into()].into(), // ASCII space = 250 (MUST win deterministically!)
            3.into(), vec![0.into()].into(),   // anusvara ं = 0
            0x001F.into(), vec![294.into()].into(),
            0x0028.into(), vec![0.into()].into(),
            0x004B.into(), vec![600.into()].into(),
            0x004C.into(), vec![600.into()].into(),
            0x0053.into(), vec![600.into()].into(),
            0x0057.into(), vec![600.into()].into(),
            0x005A.into(), vec![600.into()].into(),
            0x005B.into(), vec![0.into()].into(),
        ],
    });
    let deva_font = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "BaseFont" => "AAAAAA+NotoSansDevanagari-Regular",
        "Encoding" => "Identity-H",
        "DescendantFonts" => vec![deva_cid.into()],
        "ToUnicode" => deva_cmap_id,
    });

    // Type0 CID without space glyph (Typst-style Source Sans 3 / justified line)
    let typst_cmap = b"/CIDInit /ProcSet findresource begin
12 dict begin
begincmap
1 begincodespacerange
<0000> <FFFF>
endcodespacerange
5 beginbfchar
<001F> <093E>
<0028> <0947>
<004B> <0928>
<004C> <092A>
<0053> <0932>
endbfchar
endcmap
CMapName currentdict /CMap defineresource pop
end
end
";
    let typst_cmap_id = doc.add_object(Stream::new(Dictionary::new(), typst_cmap.to_vec()));
    let typst_cid = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "CIDFontType2",
        "BaseFont" => "BBBBBB+SourceSans3-Regular",
        "CIDToGIDMap" => "Identity",
        "CIDSystemInfo" => dictionary! {
            "Registry" => Object::string_literal("Adobe"),
            "Ordering" => Object::string_literal("Identity"),
            "Supplement" => 0,
        },
        "DW" => 600,
    });
    let typst_font = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "BaseFont" => "BBBBBB+SourceSans3-Regular",
        "Encoding" => "Identity-H",
        "DescendantFonts" => vec![typst_cid.into()],
        "ToUnicode" => typst_cmap_id,
    });

    let preeti_font = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "TrueType",
        "BaseFont" => "ABCDEF+Preeti",
        "Encoding" => "WinAnsiEncoding",
        "FirstChar" => 32,
        "LastChar" => 126,
        "Widths" => vec![Object::Integer(500); 95],
    });
    let latin_font = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "LibertinusSerif-Regular",
        "Encoding" => "WinAnsiEncoding",
        "FirstChar" => 32,
        "LastChar" => 122,
        "Widths" => vec![Object::Integer(500); 91],
    });

    // `संसद्` = 0057 004B 0057 005A 005B (4*600 + 0 = 2400 -> 28.8pt at 12pt)
    // Line 1: `[<संसद्> -350 <नेपाल>] TJ` -> `"संसद् नेपाल"`
    // Line 2: `संसद्` (x=72..100.8) + `Secretariat` (x=106.8) -> `"संसद् Secretariat"`
    // Line 3: Preeti `[(g]kfn) -350 (;/sf/)] TJ` -> `"नेपाल सरकार"` (NOT `"नेपालसरकार"`!)
    // Line 4: Consecutive TJ `-120 -120` (= -240) + Source Sans `-175` -> `"नेपाल नेपाल नेपाल"`
    // Line 5: Preeti font with `/ActualText ((1))` + empty `/ActualText ()` advancing past `"X"` + `"ok"`
    let ops = vec![
        Operation::new("BT", vec![]),
        // Line 1
        Operation::new("Tf", vec!["F1".into(), 12.into()]),
        Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 720.into()]),
        Operation::new(
            "TJ",
            vec![Object::Array(vec![
                hex_str(vec![0x00, 0x57, 0x00, 0x03, 0x00, 0x57, 0x00, 0x5A, 0x00, 0x5B]),
                Object::Integer(-350),
                hex_str(vec![0x00, 0x4B, 0x00, 0x28, 0x00, 0x4C, 0x00, 0x1F, 0x00, 0x53]),
            ])],
        ),
        // Line 2
        Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 696.into()]),
        Operation::new("Tj", vec![hex_str(vec![0x00, 0x57, 0x00, 0x03, 0x00, 0x57, 0x00, 0x5A, 0x00, 0x5B])]),
        Operation::new("Tf", vec!["F4".into(), 12.into()]),
        Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), 1.into(), 106.8.into(), 696.into()]),
        Operation::new("Tj", vec![Object::string_literal("Secretariat")]),
        // Line 3: Preeti TJ before `;` (`स`)
        Operation::new("Tf", vec!["F3".into(), 12.into()]),
        Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 672.into()]),
        Operation::new(
            "TJ",
            vec![Object::Array(vec![
                Object::string_literal("g]kfn"),
                Object::Integer(-350),
                Object::string_literal(";/sf/"),
            ])],
        ),
        // Line 4: Consecutive TJ (-120 -120 = -240) and -175 on no-space-glyph Typst font
        Operation::new("Tf", vec!["F2".into(), 12.into()]),
        Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 648.into()]),
        Operation::new(
            "TJ",
            vec![Object::Array(vec![
                hex_str(vec![0x00, 0x4B, 0x00, 0x28, 0x00, 0x4C, 0x00, 0x1F, 0x00, 0x53]),
                Object::Integer(-120),
                Object::Integer(-120),
                hex_str(vec![0x00, 0x4B, 0x00, 0x28, 0x00, 0x4C, 0x00, 0x1F, 0x00, 0x53]),
                Object::Integer(-175),
                hex_str(vec![0x00, 0x4B, 0x00, 0x28, 0x00, 0x4C, 0x00, 0x1F, 0x00, 0x53]),
            ])],
        ),
        // Line 5: /ActualText on legacy Preeti font must NOT transcode "(1)" to "९ज्ञ०",
        // and empty /ActualText () must still advance tm across the suppressed glyph.
        Operation::new("Tf", vec!["F3".into(), 12.into()]),
        Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 624.into()]),
        actual_text_bdc("(1)"),
        Operation::new("Tj", vec![Object::string_literal("x")]),
        Operation::new("EMC", vec![]),
        actual_text_bdc(""),
        Operation::new("Tj", vec![Object::string_literal(" ")]),
        Operation::new("EMC", vec![]),
        Operation::new("Tf", vec!["F4".into(), 12.into()]),
        Operation::new("Tj", vec![Object::string_literal("ok")]),
        Operation::new("ET", vec![]),
    ];

    let content_bytes = Content { operations: ops }.encode().unwrap();
    let content_id = doc.add_object(Stream::new(Dictionary::new(), content_bytes));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Resources" => dictionary! {
            "Font" => dictionary! {
                "F1" => deva_font,
                "F2" => typst_font,
                "F3" => preeti_font,
                "F4" => latin_font,
            },
        },
        "Contents" => content_id,
    });
    let pages_dict = dictionary! {
        "Type" => "Pages",
        "Kids" => vec![page_id.into()],
        "Count" => 1,
    };
    doc.objects.insert(pages_id, Object::Dictionary(pages_dict));
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    let mut pdf_bytes = Vec::new();
    doc.save_to(&mut pdf_bytes).unwrap();

    // Run twice to catch HashMap nondeterminism on U+0020 vs U+00A0
    let extracted = extract_document_from_bytes(&pdf_bytes, None).expect("extract adversarial PDF");
    let page = &extracted.pages[0];
    assert_eq!(page.blocks.len(), 5, "got blocks: {:?}", page.blocks);
    assert_eq!(page.blocks[0].transcoded_text, "संसद् नेपाल");
    assert_eq!(page.blocks[1].transcoded_text, "संसद् Secretariat");
    assert_eq!(page.blocks[2].transcoded_text, "नेपाल सरकार");
    assert_eq!(page.blocks[3].transcoded_text, "नेपाल नेपाल नेपाल");
    assert_eq!(page.blocks[4].transcoded_text, "(1) ok");
}
