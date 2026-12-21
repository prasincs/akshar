use akshar_pdf::{extract_document_from_bytes, render_block_crop, render_page_png};
use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, Stream, StringFormat, dictionary};

fn hex_str(bytes: Vec<u8>) -> Object {
    Object::String(bytes, StringFormat::Hexadecimal)
}

fn save_doc(doc: &mut Document) -> Vec<u8> {
    let mut out = Vec::new();
    doc.save_to(&mut out).expect("save synthetic PDF");
    out
}

/// Find the normalized `[x0, y0, x1, y1]` bounding box of all non-white ink pixels in a PNG.
fn find_ink_bbox_norm(png_bytes: &[u8]) -> Option<(f32, f32, f32, f32, u32, u32)> {
    let img = image::load_from_memory(png_bytes).ok()?.to_rgb8();
    let (w, h) = img.dimensions();
    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    let mut found = false;
    for y in 0..h {
        for x in 0..w {
            let p = img.get_pixel(x, y);
            if p[0] < 245 || p[1] < 245 || p[2] < 245 {
                found = true;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    if !found {
        return None;
    }
    Some((
        min_x as f32 / w as f32,
        min_y as f32 / h as f32,
        (max_x + 1) as f32 / w as f32,
        (max_y + 1) as f32 / h as f32,
        w,
        h,
    ))
}

fn count_dark_pixels(png_bytes: &[u8]) -> usize {
    let img = image::load_from_memory(png_bytes)
        .expect("decode png")
        .to_rgb8();
    img.pixels()
        .filter(|p| p[0] < 230 || p[1] < 230 || p[2] < 230)
        .count()
}

// ============================================================================
// Issue #9: Form XObjects (/Do), Inherited /Resources, /Encoding /Differences,
//           & Token-Stream beginbfrange CMap Parser
// ============================================================================

#[test]
fn form_xobject_do_composes_matrix_uses_scoped_resources_and_skips_images() {
    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();

    let preeti_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "ABCDEF+Preeti",
        "Encoding" => "WinAnsiEncoding",
    });
    let helv_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });

    // Image XObject (must be cleanly skipped by /Do)
    let image_xobj_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 1,
            "Height" => 1,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
        },
        vec![255, 255, 255],
    ));

    // Inner Form XObject: omits /Resources (inherits parent Form's /F1 = Helvetica), shifts Y by -30
    let inner_ops = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 12.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 50.into(), 700.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("Nested Form Subline")]),
            Operation::new("ET", vec![]),
        ],
    };
    let inner_form_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 500.into(), 800.into()],
            "Matrix" => vec![1.into(), 0.into(), 0.into(), 1.into(), 0.into(), (-30).into()],
        },
        inner_ops.encode().unwrap(),
    ));

    // Outer Form XObject: defines its OWN /F1 (Helvetica, overriding page's Preeti /F1),
    // has /Matrix translating (+10, +20), and invokes /FmInner Do.
    let outer_ops = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 12.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 50.into(), 700.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("Outer Form Header 2081")]),
            Operation::new("ET", vec![]),
            Operation::new("Do", vec!["FmInner".into()]),
        ],
    };
    let outer_form_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 500.into(), 800.into()],
            "Matrix" => vec![1.into(), 0.into(), 0.into(), 1.into(), 10.into(), 20.into()],
            "Resources" => dictionary! {
                "Font" => dictionary! {
                    "F1" => helv_id,
                },
                "XObject" => dictionary! {
                    "FmInner" => inner_form_id,
                },
            },
        },
        outer_ops.encode().unwrap(),
    ));

    // Page stream:
    // 1. /Im1 Do (skipped image)
    // 2. q 1 0 0 1 40 10 cm /FmOuter Do Q  -> outer text lands at x = 50+10+40 = 100, y = 700+20+10 = 730
    //                                         inner text lands at x = 100, y = 730-30 = 700
    // 3. Page-level Preeti text using page's /F1 (must NOT be overwritten by outer form's /F1!)
    let page_ops = Content {
        operations: vec![
            Operation::new("Do", vec!["Im1".into()]),
            Operation::new("q", vec![]),
            Operation::new(
                "cm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 40.into(), 10.into()],
            ),
            Operation::new("Do", vec!["FmOuter".into()]),
            Operation::new("Q", vec![]),
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 14.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 640.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("g]kfn ;/sf/")]),
            Operation::new("ET", vec![]),
        ],
    };
    let content_id = doc.add_object(Stream::new(Dictionary::new(), page_ops.encode().unwrap()));

    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => content_id,
        "Resources" => dictionary! {
            "Font" => dictionary! {
                "F1" => preeti_id,
            },
            "XObject" => dictionary! {
                "Im1" => image_xobj_id,
                "FmOuter" => outer_form_id,
            },
        },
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

    let pdf = save_doc(&mut doc);
    let extracted = extract_document_from_bytes(&pdf, None).expect("extract Form XObject PDF");
    let page = &extracted.pages[0];
    assert_eq!(page.blocks.len(), 3);
    assert_eq!(page.blocks[0].transcoded_text, "Outer Form Header 2081");
    assert_eq!(page.blocks[1].transcoded_text, "Nested Form Subline");
    assert_eq!(page.blocks[2].transcoded_text, "नेपाल सरकार");

    // Verify composed CTM + Form /Matrix coordinates:
    // Outer Form text sits at x = 100 / 612 (~0.1634), y_top = (792 - 730 - 10.2) / 792 (~0.0654)
    assert!(
        (page.blocks[0].bbox.x0 - (100.0 / 612.0)).abs() < 0.005,
        "outer x0 = {}",
        page.blocks[0].bbox.x0
    );
    assert!(
        (page.blocks[1].bbox.x0 - (100.0 / 612.0)).abs() < 0.005,
        "inner x0 = {}",
        page.blocks[1].bbox.x0
    );
    assert!(
        page.blocks[1].bbox.y0 > page.blocks[0].bbox.y0,
        "inner form shifted -30pt should sit below outer form"
    );
}

#[test]
fn form_xobject_cyclic_do_terminates_via_depth_guard() {
    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();
    let fm_a_id = doc.new_object_id();
    let fm_b_id = doc.new_object_id();

    let helv_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });

    let ops_a = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 12.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 720.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("CycleA")]),
            Operation::new("ET", vec![]),
            Operation::new("Do", vec!["FmB".into()]),
        ],
    };
    let ops_b = Content {
        operations: vec![Operation::new("Do", vec!["FmA".into()])],
    };

    doc.objects.insert(
        fm_a_id,
        Object::Stream(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            },
            ops_a.encode().unwrap(),
        )),
    );
    doc.objects.insert(
        fm_b_id,
        Object::Stream(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            },
            ops_b.encode().unwrap(),
        )),
    );

    let page_ops = Content {
        operations: vec![Operation::new("Do", vec!["FmA".into()])],
    };
    let content_id = doc.add_object(Stream::new(Dictionary::new(), page_ops.encode().unwrap()));

    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => content_id,
        "Resources" => dictionary! {
            "Font" => dictionary! { "F1" => helv_id },
            "XObject" => dictionary! { "FmA" => fm_a_id, "FmB" => fm_b_id },
        },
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

    let pdf = save_doc(&mut doc);
    let extracted = extract_document_from_bytes(&pdf, None).expect("cyclic Form XObject terminates");
    assert_eq!(extracted.page_count, 1);
    assert_eq!(extracted.pages[0].blocks[0].transcoded_text, "CycleA");
}

#[test]
fn inherited_resources_from_pages_parent_and_child_override() {
    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();

    let preeti_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "ABCDEF+Preeti",
        "Encoding" => "WinAnsiEncoding",
    });
    let helv_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });

    // Shared Form XObject defined on /Pages parent /Resources
    let shared_form_ops = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 12.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 660.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal(";/sf/")]),
            Operation::new("ET", vec![]),
        ],
    };
    let shared_form_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        },
        shared_form_ops.encode().unwrap(),
    ));

    // Page 1: NO /Resources dictionary at all -> inherits /F1 (Preeti), /F2 (Helvetica), /FmShared
    let p1_ops = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 12.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 720.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("g]kfn")]),
            Operation::new("Tf", vec!["F2".into(), 12.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 690.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("Inherited English")]),
            Operation::new("ET", vec![]),
            Operation::new("Do", vec!["FmShared".into()]),
        ],
    };
    let p1_content_id = doc.add_object(Stream::new(Dictionary::new(), p1_ops.encode().unwrap()));
    let page1_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => p1_content_id,
    });

    // Page 2: overrides /F2 to Preeti while still inheriting /F1 and /FmShared from /Pages!
    let p2_ops = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F2".into(), 12.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 720.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("g]kfn")]),
            Operation::new("ET", vec![]),
            Operation::new("Do", vec!["FmShared".into()]),
        ],
    };
    let p2_content_id = doc.add_object(Stream::new(Dictionary::new(), p2_ops.encode().unwrap()));
    let page2_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => p2_content_id,
        "Resources" => dictionary! {
            "Font" => dictionary! {
                "F2" => preeti_id,
            },
        },
    });

    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page1_id.into(), page2_id.into()],
            "Count" => 2,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! {
                "Font" => dictionary! {
                    "F1" => preeti_id,
                    "F2" => helv_id,
                },
                "XObject" => dictionary! {
                    "FmShared" => shared_form_id,
                },
            },
        }),
    );

    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);

    let pdf = save_doc(&mut doc);
    let extracted = extract_document_from_bytes(&pdf, None).expect("extract inherited resources");
    assert_eq!(extracted.page_count, 2);

    assert_eq!(extracted.pages[0].blocks.len(), 3);
    assert_eq!(extracted.pages[0].blocks[0].transcoded_text, "नेपाल");
    assert_eq!(
        extracted.pages[0].blocks[1].transcoded_text,
        "Inherited English"
    );
    assert_eq!(extracted.pages[0].blocks[2].transcoded_text, "सरकार");

    assert_eq!(extracted.pages[1].blocks.len(), 2);
    assert_eq!(extracted.pages[1].blocks[0].transcoded_text, "नेपाल");
    assert_eq!(extracted.pages[1].blocks[1].transcoded_text, "सरकार");
}

#[test]
fn encoding_differences_maps_remapped_preeti_high_bytes_and_agl_glyphs() {
    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();

    // Subsetted Preeti font remapping Preeti high-byte glyphs via /Encoding /Differences:
    //   0x01 -> /guillemotleft (« = ्र)
    //   0x02 -> /section (§ = ट्ट)
    //   0x03 -> /ordfeminine (ª = ङ)
    //   0x04 -> /divide (÷ = /)
    let preeti_enc_id = doc.add_object(dictionary! {
        "Type" => "Encoding",
        "BaseEncoding" => "WinAnsiEncoding",
        "Differences" => vec![
            1.into(),
            Object::Name(b"guillemotleft".to_vec()),
            Object::Name(b"section".to_vec()),
            Object::Name(b"ordfeminine".to_vec()),
            Object::Name(b"divide".to_vec()),
        ],
    });
    let preeti_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "ABCDEF+Preeti",
        "Encoding" => preeti_enc_id,
    });

    // Simple Unicode-named font using /uniXXXX and /uXXXX in /Differences
    let uni_enc_id = doc.add_object(dictionary! {
        "Type" => "Encoding",
        "BaseEncoding" => "WinAnsiEncoding",
        "Differences" => vec![
            128.into(),
            Object::Name(b"uni0928".to_vec()),         // न
            Object::Name(b"uni0947".to_vec()),         // े
            Object::Name(b"uni092A093E".to_vec()),     // पा
            Object::Name(b"u0932".to_vec()),           // ल
        ],
    });
    let custom_font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "CustomSimple",
        "Encoding" => uni_enc_id,
    });

    let ops = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 14.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 720.into()],
            ),
            // "/lhi6\x01]zg" -> "/lhi6«]zg" -> "रजिष्ट्रेशन"
            Operation::new(
                "Tj",
                vec![Object::String(
                    b"/lhi6\x01]zg".to_vec(),
                    StringFormat::Literal,
                )],
            ),
            Operation::new("Td", vec![0.into(), (-24).into()]),
            // "@)*!\x04)$\x04!%" -> "@)*!÷)$÷!%" -> "२०८१/०४/१५"
            Operation::new(
                "Tj",
                vec![Object::String(
                    b"@)*!\x04)$\x04!%".to_vec(),
                    StringFormat::Literal,
                )],
            ),
            Operation::new("Td", vec![0.into(), (-24).into()]),
            // "k\x02 \x03" -> "k§ ª" -> "पट्ट ङ"
            Operation::new(
                "Tj",
                vec![Object::String(
                    b"k\x02 \x03".to_vec(),
                    StringFormat::Literal,
                )],
            ),
            Operation::new("Tf", vec!["F2".into(), 14.into()]),
            Operation::new("Td", vec![0.into(), (-24).into()]),
            Operation::new(
                "Tj",
                vec![hex_str(vec![0x80, 0x81, 0x82, 0x83])],
            ),
            Operation::new("ET", vec![]),
        ],
    };
    let content_id = doc.add_object(Stream::new(Dictionary::new(), ops.encode().unwrap()));

    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => content_id,
        "Resources" => dictionary! {
            "Font" => dictionary! {
                "F1" => preeti_id,
                "F2" => custom_font_id,
            },
        },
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

    let pdf = save_doc(&mut doc);
    let extracted = extract_document_from_bytes(&pdf, None).expect("extract /Differences PDF");
    let page = &extracted.pages[0];
    assert_eq!(page.blocks.len(), 4);
    assert_eq!(page.blocks[0].transcoded_text, "रजिष्ट्रेशन");
    assert_eq!(page.blocks[1].transcoded_text, "२०८१/०४/१५");
    assert_eq!(page.blocks[2].transcoded_text, "पट्ट ङ");
    assert_eq!(page.blocks[3].transcoded_text, "नेपाल");
}

#[test]
fn token_stream_cmap_multiline_bfrange_arrays_ligatures_and_surrogates() {
    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();

    let cmap = b"/CIDInit /ProcSet findresource begin
12 dict begin
begincmap
/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def
% Comment with fake <FFFF> tokens inside
/CMapName /Adobe-Identity-UCS def
/CMapType 2 def
1 begincodespacerange
<0000> <FFFF>
endcodespacerange
1 beginbfchar
<0003> <0020>
endbfchar
3 beginbfrange
<0010> <0013> [
  <092A094D0930>
  <0924094D0930>
  <0915094D0937>
  <0936094D0930>
]
<0020> <0024> <0915>
<0030> <0031> <D835DC00>
endbfrange
endcmap
CMapName currentdict /CMap defineresource pop
end
end
";
    let cmap_id = doc.add_object(Stream::new(Dictionary::new(), cmap.to_vec()));

    let cid_font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "CIDFontType2",
        "BaseFont" => "AAAAAA+Kalimati",
        "CIDToGIDMap" => "Identity",
        "DW" => 600,
        "CIDSystemInfo" => dictionary! {
            "Registry" => Object::string_literal("Adobe"),
            "Ordering" => Object::string_literal("Identity"),
            "Supplement" => 0,
        },
    });
    let type0_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "BaseFont" => "AAAAAA+Kalimati",
        "Encoding" => "Identity-H",
        "DescendantFonts" => vec![cid_font_id.into()],
        "ToUnicode" => cmap_id,
    });

    let ops = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 12.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 720.into()],
            ),
            // Multiline bfrange array ligatures: प्र त्र क्ष श्र
            Operation::new(
                "Tj",
                vec![hex_str(vec![
                    0x00, 0x10, 0x00, 0x03, 0x00, 0x11, 0x00, 0x03, 0x00, 0x12, 0x00, 0x03, 0x00,
                    0x13,
                ])],
            ),
            Operation::new("Td", vec![0.into(), (-24).into()]),
            // Sequential BMP bfrange: कखगघङ
            Operation::new(
                "Tj",
                vec![hex_str(vec![
                    0x00, 0x20, 0x00, 0x21, 0x00, 0x22, 0x00, 0x23, 0x00, 0x24,
                ])],
            ),
            Operation::new("Td", vec![0.into(), (-24).into()]),
            // Surrogate pair bfrange: U+1D400 U+1D401 ("𝐀𝐁")
            Operation::new("Tj", vec![hex_str(vec![0x00, 0x30, 0x00, 0x31])]),
            Operation::new("ET", vec![]),
        ],
    };
    let content_id = doc.add_object(Stream::new(Dictionary::new(), ops.encode().unwrap()));

    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => content_id,
        "Resources" => dictionary! {
            "Font" => dictionary! { "F1" => type0_id },
        },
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

    let pdf = save_doc(&mut doc);
    let extracted = extract_document_from_bytes(&pdf, None).expect("extract multiline bfrange PDF");
    let page = &extracted.pages[0];
    assert_eq!(page.blocks.len(), 3);
    assert_eq!(page.blocks[0].transcoded_text, "प्र त्र क्ष श्र");
    assert_eq!(page.blocks[1].transcoded_text, "कखगघङ");
    assert_eq!(page.blocks[2].transcoded_text, "\u{1D400}\u{1D401}");
}

// ============================================================================
// Issue #13: Overprint Faux-Bold Deduplication, Multi-Column & Mixed-Data
//            Table Splitting, & Gap-Gated Font-Switch Spacing
// ============================================================================

#[test]
fn overprint_faux_bold_deduplicates_and_marks_bold() {
    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();

    let preeti_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "ABCDEF+Preeti",
        "Encoding" => "WinAnsiEncoding",
    });

    let ops = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 14.into()]),
            // Heading line 1: immediate double-strike overprint at +0.35pt X, +0.15pt Y
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 740.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("g]kfn ;/sf/")]),
            Operation::new(
                "Tm",
                vec![
                    1.into(),
                    0.into(),
                    0.into(),
                    1.into(),
                    72.35.into(),
                    740.15.into(),
                ],
            ),
            Operation::new("Tj", vec![Object::string_literal("g]kfn ;/sf/")]),
            // Heading line 2: full-line second-pass overprint (non-adjacent duplicates!)
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 700.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("g]kfn")]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 118.into(), 700.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal(";/sf/")]),
            Operation::new(
                "Tm",
                vec![
                    1.into(),
                    0.into(),
                    0.into(),
                    1.into(),
                    72.4.into(),
                    700.0.into(),
                ],
            ),
            Operation::new("Tj", vec![Object::string_literal("g]kfn")]),
            Operation::new(
                "Tm",
                vec![
                    1.into(),
                    0.into(),
                    0.into(),
                    1.into(),
                    118.4.into(),
                    700.0.into(),
                ],
            ),
            Operation::new("Tj", vec![Object::string_literal(";/sf/")]),
            // Normal non-bold body line drawn once
            Operation::new("Tf", vec!["F1".into(), 12.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 650.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("g]kfn /fhkq")]),
            Operation::new("ET", vec![]),
        ],
    };
    let content_id = doc.add_object(Stream::new(Dictionary::new(), ops.encode().unwrap()));

    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => content_id,
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => preeti_id } },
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

    let pdf = save_doc(&mut doc);
    let extracted = extract_document_from_bytes(&pdf, None).expect("extract overprint PDF");
    let page = &extracted.pages[0];

    assert_eq!(page.blocks.len(), 3);
    assert_eq!(page.blocks[0].transcoded_text, "नेपाल सरकार");
    assert!(
        page.blocks[0].style.bold,
        "overprint line 1 must be marked bold"
    );
    assert!(
        page.raw_spans[0].is_faux_bold,
        "surviving span must have is_faux_bold = true"
    );

    assert_eq!(page.blocks[1].transcoded_text, "नेपाल सरकार");
    assert!(
        page.blocks[1].style.bold,
        "full-line overprint pass 2 must be deduplicated and marked bold"
    );

    assert_eq!(page.blocks[2].transcoded_text, "नेपाल राजपत्र");
    assert!(
        !page.blocks[2].style.bold,
        "normal single-strike body text must remain non-bold"
    );
}

#[test]
fn two_column_rajpatra_layout_splits_columns_cleanly() {
    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();

    let widths: Vec<Object> = (32..=126).map(|_| Object::Integer(500)).collect();
    let preeti_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "TrueType",
        "BaseFont" => "ABCDEF+Preeti",
        "FirstChar" => 32,
        "LastChar" => 126,
        "Widths" => widths,
        "Encoding" => "WinAnsiEncoding",
    });

    // 2-column A4 page (595x842):
    // Left col at x=48..~200, gutter ~110pt (> 3.0 * 11pt = 33pt), Right col at x=315..~480
    let rows = [
        ("g]kfn ;/sf/", "g]kfn /fhkq"),
        ("k/dfb]z hf/L", ";+ljwfg ;+zf]wg"),
        ("cfly{s jif{ @)*!", "afh]6 k|ltj]bg"),
    ];
    let mut ops = vec![
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F1".into(), 11.into()]),
    ];
    for (idx, (left, right)) in rows.iter().enumerate() {
        let y = 760 - (idx as i64) * 22;
        ops.push(Operation::new(
            "Tm",
            vec![1.into(), 0.into(), 0.into(), 1.into(), 48.into(), y.into()],
        ));
        ops.push(Operation::new("Tj", vec![Object::string_literal(*left)]));
        ops.push(Operation::new(
            "Tm",
            vec![1.into(), 0.into(), 0.into(), 1.into(), 315.into(), y.into()],
        ));
        ops.push(Operation::new("Tj", vec![Object::string_literal(*right)]));
    }
    ops.push(Operation::new("ET", vec![]));

    let content_id = doc.add_object(Stream::new(
        Dictionary::new(),
        Content { operations: ops }.encode().unwrap(),
    ));

    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => content_id,
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => preeti_id } },
        "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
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

    let pdf = save_doc(&mut doc);
    let extracted = extract_document_from_bytes(&pdf, None).expect("extract 2-column Rajpatra");
    let page = &extracted.pages[0];

    let texts: Vec<&str> = page
        .blocks
        .iter()
        .map(|b| b.transcoded_text.as_str())
        .collect();
    assert_eq!(
        texts.len(),
        6,
        "expected 2 columns x 3 rows = 6 blocks, got {texts:?}"
    );
    assert_eq!(texts[0], "नेपाल सरकार");
    assert_eq!(texts[1], "नेपाल राजपत्र");
    assert!(page.blocks[0].bbox.x1 < page.blocks[1].bbox.x0);
    assert!(page.blocks[2].bbox.x1 < page.blocks[3].bbox.x0);
    assert!(page.blocks[4].bbox.x1 < page.blocks[5].bbox.x0);
}

#[test]
fn mixed_data_financial_table_splits_columns_preserving_lr_order() {
    // Regression test for NRB / OAG financial tables with mixed Nepali Devanagari labels,
    // inline English acronyms/headers, and Arabic + Devanagari numeric & percentage columns.
    for include_widths in [true, false] {
        let mut doc = Document::with_version("1.4");
        let pages_id = doc.new_object_id();

        let widths: Vec<Object> = (32..=126).map(|_| Object::Integer(500)).collect();
        let mut preeti_dict = dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "ABCDEF+Preeti",
            "Encoding" => "WinAnsiEncoding",
        };
        let mut helv_dict = dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
            "Encoding" => "WinAnsiEncoding",
        };
        if include_widths {
            preeti_dict.set("FirstChar", 32);
            preeti_dict.set("LastChar", 126);
            preeti_dict.set("Widths", widths.clone());
            helv_dict.set("FirstChar", 32);
            helv_dict.set("LastChar", 126);
            helv_dict.set("Widths", widths);
        }
        let preeti_id = doc.add_object(preeti_dict);
        let helv_id = doc.add_object(helv_dict);

        let mut ops = vec![Operation::new("BT", vec![])];

        // Row 0 (Header, y = 760):
        // Col 0: "नेपाल (Particulars)"  (inline Nepali + English separated by normal 4pt space!)
        // Col 1: "FY 2080/81"
        // Col 2: "FY 2081/82"
        // Col 3: "YoY %"
        ops.extend([
            Operation::new("Tf", vec!["F1".into(), 10.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 48.into(), 760.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("g]kfn")]),
            Operation::new("Tf", vec!["F2".into(), 10.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 78.into(), 760.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("(Particulars)")]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 260.into(), 760.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("FY 2080/81")]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 370.into(), 760.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("FY 2081/82")]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 480.into(), 760.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("YoY %")]),
        ]);

        // Row 1 (Data, y = 740): Nepali + inline English acronym + Arabic numbers + percentage
        ops.extend([
            Operation::new("Tf", vec!["F1".into(), 10.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 48.into(), 740.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal(";/sf/L")]),
            Operation::new("Tf", vec!["F2".into(), 10.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 84.into(), 740.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("(VAT)")]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 265.into(), 740.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("1,250.00")]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 375.into(), 740.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("1,480.50")]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 485.into(), 740.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("+18.4%")]),
        ]);

        // Row 2 (Data, y = 720): Nepali + inline English + Devanagari Preeti digits + percentage
        ops.extend([
            Operation::new("Tf", vec!["F1".into(), 10.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 48.into(), 720.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("g]kfn")]),
            Operation::new("Tf", vec!["F2".into(), 10.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 78.into(), 720.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("(NRB)")]),
            Operation::new("Tf", vec!["F1".into(), 10.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 268.into(), 720.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("(*)=") /* ९८०. */]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 378.into(), 720.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("!)@)") /* १०२० */]),
            Operation::new("Tf", vec!["F2".into(), 10.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 488.into(), 720.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("+4.1%")]),
        ]);
        ops.push(Operation::new("ET", vec![]));

        let content_id = doc.add_object(Stream::new(
            Dictionary::new(),
            Content { operations: ops }.encode().unwrap(),
        ));

        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content_id,
            "Resources" => dictionary! {
                "Font" => dictionary! {
                    "F1" => preeti_id,
                    "F2" => helv_id,
                },
            },
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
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

        let pdf = save_doc(&mut doc);
        let extracted =
            extract_document_from_bytes(&pdf, None).expect("extract mixed-data financial table");
        let page = &extracted.pages[0];
        let texts: Vec<&str> = page
            .blocks
            .iter()
            .map(|b| b.transcoded_text.as_str())
            .collect();

        assert_eq!(
            texts,
            vec![
                "नेपाल (Particulars)",
                "FY 2080/81",
                "FY 2081/82",
                "YoY %",
                "सरकारी (VAT)",
                "1,250.00",
                "1,480.50",
                "+18.4%",
                "नेपाल (NRB)",
                "९८०.",
                "१०२०",
                "+4.1%",
            ],
            "include_widths={include_widths}: mixed-data table rows must split into L->R column blocks"
        );

        // Verify strict left-to-right column ordering on every row
        for row in 0..3 {
            let row_blocks = &page.blocks[row * 4..(row + 1) * 4];
            for c in 0..3 {
                assert!(
                    row_blocks[c].bbox.x1 < row_blocks[c + 1].bbox.x0,
                    "include_widths={include_widths} row={row} col={c}: blocks overlap horizontally"
                );
            }
        }
    }
}

#[test]
fn mid_word_font_subset_switch_does_not_split_word() {
    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();

    let cmap = b"/CIDInit /ProcSet findresource begin
12 dict begin
begincmap
1 begincodespacerange
<0000> <FFFF>
endcodespacerange
7 beginbfchar
<0010> <092A094D0930>
<0011> <0936093E>
<0012> <09380928>
<0020> <09280947092A093E0932>
<0021> <0915094B>
<0030> <093809300915093E0930>
<0031> <0032003000380031>
endbfchar
endcmap
end
end
";
    let cmap_id = doc.add_object(Stream::new(Dictionary::new(), cmap.to_vec()));

    let make_type0 = |doc: &mut Document, base_name: &str| {
        let cid_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "CIDFontType2",
            "BaseFont" => base_name,
            "CIDToGIDMap" => "Identity",
            "DW" => 1000,
            "CIDSystemInfo" => dictionary! {
                "Registry" => Object::string_literal("Adobe"),
                "Ordering" => Object::string_literal("Identity"),
                "Supplement" => 0,
            },
        });
        doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type0",
            "BaseFont" => base_name,
            "Encoding" => "Identity-H",
            "DescendantFonts" => vec![cid_id.into()],
            "ToUnicode" => cmap_id,
        })
    };

    let f_kalimati_a = make_type0(&mut doc, "AAAAAA+Kalimati");
    let f_kalimati_b = make_type0(&mut doc, "BBBBBB+Kalimati");
    let f_mangal = make_type0(&mut doc, "CCCCCC+Mangal");

    let ops = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            // Line 1: mid-word subset switch (AAAAAA+Kalimati -> BBBBBB+Kalimati) with 0pt gap -> "प्रशासन"
            Operation::new("Tf", vec!["F1".into(), 12.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 720.into()],
            ),
            Operation::new("Tj", vec![hex_str(vec![0x00, 0x10])]), // 1 CID * DW 1000 * 12pt = 12pt -> x1 = 84
            Operation::new("Tf", vec!["F2".into(), 12.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 84.into(), 720.into()],
            ),
            Operation::new("Tj", vec![hex_str(vec![0x00, 0x11, 0x00, 0x12])]),
            // Line 2: mid-word fallback font family switch (Kalimati -> Mangal) with 0pt gap -> "नेपालको"
            Operation::new("Tf", vec!["F1".into(), 12.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 690.into()],
            ),
            Operation::new("Tj", vec![hex_str(vec![0x00, 0x20])]), // x1 = 84
            Operation::new("Tf", vec!["F3".into(), 12.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 84.into(), 690.into()],
            ),
            Operation::new("Tj", vec![hex_str(vec![0x00, 0x21])]),
            // Line 3: cross-font switch WITH positive 4pt visual gap -> "सरकार 2081"
            Operation::new("Tf", vec!["F1".into(), 12.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 660.into()],
            ),
            Operation::new("Tj", vec![hex_str(vec![0x00, 0x30])]), // x1 = 84
            Operation::new("Tf", vec!["F3".into(), 12.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 88.into(), 660.into()],
            ),
            Operation::new("Tj", vec![hex_str(vec![0x00, 0x31])]),
            Operation::new("ET", vec![]),
        ],
    };
    let content_id = doc.add_object(Stream::new(Dictionary::new(), ops.encode().unwrap()));

    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => content_id,
        "Resources" => dictionary! {
            "Font" => dictionary! {
                "F1" => f_kalimati_a,
                "F2" => f_kalimati_b,
                "F3" => f_mangal,
            },
        },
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

    let pdf = save_doc(&mut doc);
    let extracted = extract_document_from_bytes(&pdf, None).expect("extract font switch PDF");
    let page = &extracted.pages[0];
    assert_eq!(page.blocks.len(), 3);
    assert_eq!(page.blocks[0].transcoded_text, "प्रशासन");
    assert_eq!(page.blocks[1].transcoded_text, "नेपालको");
    assert_eq!(page.blocks[2].transcoded_text, "सरकार 2081");
}

// ============================================================================
// Issue #14: Inheritable /CropBox & /Rotate Normalization + Rotated Tm
//            (verified pixel-for-pixel against hayro rendered PNGs!)
// ============================================================================

fn build_cropped_rotated_renderable_pdf(
    media_box: [i64; 4],
    crop_box: Option<[i64; 4]>,
    inherit_crop_and_rotate: bool,
    rotate: i64,
    tm: [f32; 6],
    text: &str,
) -> Vec<u8> {
    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();

    let helv_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });

    let ops = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 24.into()]),
            Operation::new(
                "Tm",
                vec![
                    tm[0].into(),
                    tm[1].into(),
                    tm[2].into(),
                    tm[3].into(),
                    tm[4].into(),
                    tm[5].into(),
                ],
            ),
            Operation::new("Tj", vec![Object::string_literal(text)]),
            Operation::new("ET", vec![]),
        ],
    };
    let content_id = doc.add_object(Stream::new(Dictionary::new(), ops.encode().unwrap()));

    let mut page_dict = dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => content_id,
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => helv_id } },
    };
    let mut pages_dict = dictionary! {
        "Type" => "Pages",
        "Count" => 1,
        "MediaBox" => media_box.iter().map(|&v| Object::Integer(v)).collect::<Vec<_>>(),
    };

    if inherit_crop_and_rotate {
        if let Some(cb) = crop_box {
            pages_dict.set(
                "CropBox",
                cb.iter().map(|&v| Object::Integer(v)).collect::<Vec<_>>(),
            );
        }
        if rotate != 0 {
            pages_dict.set("Rotate", rotate);
        }
    } else {
        if let Some(cb) = crop_box {
            page_dict.set(
                "CropBox",
                cb.iter().map(|&v| Object::Integer(v)).collect::<Vec<_>>(),
            );
        }
        if rotate != 0 {
            page_dict.set("Rotate", rotate);
        }
    }

    let page_id = doc.add_object(page_dict);
    pages_dict.set("Kids", vec![page_id.into()]);
    doc.objects.insert(pages_id, Object::Dictionary(pages_dict));

    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    save_doc(&mut doc)
}

#[test]
fn cropbox_and_rotate_0_90_180_270_align_with_hayro_rendered_pixels() {
    // Test all four PDF /Rotate angles (including negative -90 == 270 and inherited /CropBox & /Rotate
    // from /Pages!) with off-center text so any axis swap or sign flip is immediately caught.
    struct Case {
        name: &'static str,
        media_box: [i64; 4],
        crop_box: Option<[i64; 4]>,
        inherit: bool,
        rotate: i64,
        tm: [f32; 6],
        expected_w: f32,
        expected_h: f32,
    }

    let cases = [
        Case {
            name: "cropbox_offset_rot0_inherited",
            media_box: [0, 0, 612, 792],
            crop_box: Some([60, 80, 560, 680]), // 500 x 600
            inherit: true,
            rotate: 0,
            tm: [1.0, 0.0, 0.0, 1.0, 140.0, 540.0],
            expected_w: 500.0,
            expected_h: 600.0,
        },
        Case {
            name: "cropbox_rot90_rotated_tm_horizontal_visual",
            media_box: [0, 0, 612, 792],
            crop_box: Some([50, 60, 550, 700]), // base 500 x 640 -> visual 640 x 500
            inherit: false,
            rotate: 90,
            // Drawn vertically along +Y in user space -> reads horizontally left-to-right under /Rotate 90!
            tm: [0.0, 1.0, -1.0, 0.0, 160.0, 180.0],
            expected_w: 640.0,
            expected_h: 500.0,
        },
        Case {
            name: "cropbox_rot180_upside_down",
            media_box: [0, 0, 612, 792],
            crop_box: Some([40, 40, 540, 740]), // 500 x 700
            inherit: false,
            rotate: 180,
            tm: [1.0, 0.0, 0.0, 1.0, 120.0, 200.0],
            expected_w: 500.0,
            expected_h: 700.0,
        },
        Case {
            name: "cropbox_rot_neg90_eq_270_inherited",
            media_box: [0, 0, 612, 792],
            crop_box: Some([50, 60, 550, 700]), // base 500 x 640 -> visual 640 x 500
            inherit: true,
            rotate: -90, // normalizes via rem_euclid(360) -> 270
            tm: [1.0, 0.0, 0.0, 1.0, 150.0, 220.0],
            expected_w: 640.0,
            expected_h: 500.0,
        },
        Case {
            name: "cropbox_intersected_with_mediabox",
            media_box: [0, 0, 500, 700],
            // Extends outside MediaBox -> must intersect to [50, 50, 500, 700] (450 x 650)
            crop_box: Some([50, 50, 650, 850]),
            inherit: false,
            rotate: 270,
            tm: [1.0, 0.0, 0.0, 1.0, 120.0, 260.0],
            expected_w: 650.0,
            expected_h: 450.0,
        },
    ];

    for c in cases {
        let pdf = build_cropped_rotated_renderable_pdf(
            c.media_box,
            c.crop_box,
            c.inherit,
            c.rotate,
            c.tm,
            "AKSHAR 2081",
        );

        let extracted = extract_document_from_bytes(&pdf, None).expect(c.name);
        let page = &extracted.pages[0];
        assert!(
            (page.width_pt - c.expected_w).abs() < 0.5
                && (page.height_pt - c.expected_h).abs() < 0.5,
            "{}: expected visual dims {}x{}, got {}x{}",
            c.name,
            c.expected_w,
            c.expected_h,
            page.width_pt,
            page.height_pt
        );
        assert_eq!(page.blocks.len(), 1, "{}: expected 1 block", c.name);
        let bbox = page.blocks[0].bbox;

        // Render with hayro at 144 DPI (2 px/pt) and find actual dark ink bounding box!
        let png = render_page_png(&pdf, 1, 144.0).expect("hayro render");
        let (ink_x0, ink_y0, ink_x1, ink_y1, px_w, px_h) =
            find_ink_bbox_norm(&png).unwrap_or_else(|| panic!("{}: hayro rendered no ink", c.name));

        // Verify hayro's rendered pixel dimensions match extracted width_pt / height_pt
        assert!(
            (px_w as f32 - page.width_pt * 2.0).abs() <= 2.0
                && (px_h as f32 - page.height_pt * 2.0).abs() <= 2.0,
            "{}: hayro png {}x{} vs extracted {}x{}*2",
            c.name,
            px_w,
            px_h,
            page.width_pt,
            page.height_pt
        );

        // Verify extracted normalized bbox closely tracks hayro's actual rendered ink pixels!
        assert!(
            (bbox.x0 - ink_x0).abs() < 0.04 && (bbox.y0 - ink_y0).abs() < 0.04,
            "{}: bbox top-left ({:.3}, {:.3}) diverged from hayro ink ({:.3}, {:.3}) [ink=({:.3},{:.3},{:.3},{:.3}), bbox=({:.3},{:.3},{:.3},{:.3})]",
            c.name,
            bbox.x0,
            bbox.y0,
            ink_x0,
            ink_y0,
            ink_x0,
            ink_y0,
            ink_x1,
            ink_y1,
            bbox.x0,
            bbox.y0,
            bbox.x1,
            bbox.y1,
        );
        // Verify centers overlap tightly (within 5% of page dim)
        let bbox_cx = (bbox.x0 + bbox.x1) * 0.5;
        let bbox_cy = (bbox.y0 + bbox.y1) * 0.5;
        let ink_cx = (ink_x0 + ink_x1) * 0.5;
        let ink_cy = (ink_y0 + ink_y1) * 0.5;
        assert!(
            (bbox_cx - ink_cx).abs() < 0.06 && (bbox_cy - ink_cy).abs() < 0.06,
            "{}: bbox center ({:.3}, {:.3}) diverged from hayro ink center ({:.3}, {:.3})",
            c.name,
            bbox_cx,
            bbox_cy,
            ink_cx,
            ink_cy,
        );

        // Verify hayro block crop using extracted bbox actually captures the rendered text ink!
        let crop_png = render_block_crop(&pdf, 1, bbox, 0.01, 144.0).expect("hayro block crop");
        let dark_px = count_dark_pixels(&crop_png);
        assert!(
            dark_px > 100,
            "{}: block crop captured too few dark pixels ({dark_px}) — bbox misaligned!",
            c.name
        );
    }
}

#[test]
fn rotated_tm_preserves_pending_spaces_and_vertical_extents() {
    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();

    let cmap = b"/CIDInit /ProcSet findresource begin
12 dict begin
begincmap
1 begincodespacerange
<0000> <FFFF>
endcodespacerange
3 beginbfchar
<0003> <0020>
<0010> <09280947092A093E0932>
<0011> <093809300915093E0930>
endbfchar
endcmap
end
end
";
    let cmap_id = doc.add_object(Stream::new(Dictionary::new(), cmap.to_vec()));
    let cid_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "CIDFontType2",
        "BaseFont" => "AAAAAA+Kalimati",
        "CIDToGIDMap" => "Identity",
        "DW" => 2500,
        "W" => vec![3.into(), vec![260.into()].into()],
        "CIDSystemInfo" => dictionary! {
            "Registry" => Object::string_literal("Adobe"),
            "Ordering" => Object::string_literal("Identity"),
            "Supplement" => 0,
        },
    });
    let type0_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "BaseFont" => "AAAAAA+Kalimati",
        "Encoding" => "Identity-H",
        "DescendantFonts" => vec![cid_id.into()],
        "ToUnicode" => cmap_id,
    });

    // Page rotated 90° clockwise; text drawn with Tm [0 1 -1 0 x y] along +Y becomes horizontal!
    // Standalone <0003> Tj space followed by a new Tm along +Y must preserve pending_space!
    let ops = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 12.into()]),
            Operation::new(
                "Tm",
                vec![0.into(), 1.into(), (-1).into(), 0.into(), 120.into(), 100.into()],
            ),
            Operation::new("Tj", vec![hex_str(vec![0x00, 0x10])]), // नेपाल (30pt along +Y)
            Operation::new("Tj", vec![hex_str(vec![0x00, 0x03])]), // standalone space -> pending_space
            Operation::new(
                "Tm",
                vec![0.into(), 1.into(), (-1).into(), 0.into(), 120.into(), 134.into()],
            ),
            Operation::new("Tj", vec![hex_str(vec![0x00, 0x11])]), // सरकार
            Operation::new("ET", vec![]),
        ],
    };
    let content_id = doc.add_object(Stream::new(Dictionary::new(), ops.encode().unwrap()));

    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => content_id,
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => type0_id } },
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Rotate" => 90,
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

    let pdf = save_doc(&mut doc);
    let extracted = extract_document_from_bytes(&pdf, None).expect("extract rotated Tm PDF");
    let page = &extracted.pages[0];
    assert_eq!(page.width_pt, 792.0);
    assert_eq!(page.height_pt, 612.0);
    assert_eq!(page.blocks.len(), 1);
    assert_eq!(page.blocks[0].transcoded_text, "नेपाल सरकार");
    // In visual Rotate-90 space, x runs left-to-right from 100/792 (~0.126) to ~164/792 (~0.207)
    // and y sits around 120/612 (~0.196)
    assert!((page.blocks[0].bbox.x0 - (100.0 / 792.0)).abs() < 0.01);
    assert!(page.blocks[0].bbox.x1 > page.blocks[0].bbox.x0 + 0.05);
    assert!((page.blocks[0].bbox.y0 - ((120.0 - 12.0 * 0.85) / 612.0)).abs() < 0.01);
}

#[test]
fn tight_right_aligned_unicode_mixed_data_table_splits_cleanly() {
    // Realistic dense OAG/NRB table at 10pt with 35pt column gutters, Type0 Kalimati Devanagari
    // labels + inline Helvetica English acronyms + right-aligned numbers (varying x0, aligned x1).
    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();

    let cmap = b"/CIDInit /ProcSet findresource begin
12 dict begin
begincmap
1 begincodespacerange
<0000> <FFFF>
endcodespacerange
6 beginbfchar
<0003> <0020>
<0010> <0930093E091C0938094D0935>
<0011> <09160930094D091A>
<0012> <09680966096E0967>
<0013> <09670968096B0966>
<0014> <096F096E0966>
endbfchar
endcmap
end
end
";
    let cmap_id = doc.add_object(Stream::new(Dictionary::new(), cmap.to_vec()));
    let cid_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "CIDFontType2",
        "BaseFont" => "AAAAAA+Kalimati",
        "CIDToGIDMap" => "Identity",
        "DW" => 4000,
        "W" => vec![3.into(), vec![260.into()].into()],
        "CIDSystemInfo" => dictionary! {
            "Registry" => Object::string_literal("Adobe"),
            "Ordering" => Object::string_literal("Identity"),
            "Supplement" => 0,
        },
    });
    let kalimati_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "BaseFont" => "AAAAAA+Kalimati",
        "Encoding" => "Identity-H",
        "DescendantFonts" => vec![cid_id.into()],
        "ToUnicode" => cmap_id,
    });
    let widths: Vec<Object> = (32..=126).map(|_| Object::Integer(550)).collect();
    let helv_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "FirstChar" => 32,
        "LastChar" => 126,
        "Widths" => widths,
        "Encoding" => "WinAnsiEncoding",
    });

    // At 10pt: each Kalimati multi-char CID is 40pt wide; each Helvetica char is 5.5pt wide.
    // Row 0 (y=760): "राजस्व" (48..88) + " (VAT)" (92..125) | gap=35pt | "12,450.00" (160..209.5) | gap=35.5pt | "+12.5%" (245..278)
    // Row 1 (y=746): "खर्च"   (48..88) + " (NPR)" (92..125) | gap=57pt | "450.00"    (182..215)   | gap=35pt   | "+4.0%"  (250..277.5)
    let ops = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            // Row 0 (y = 760)
            Operation::new("Tf", vec!["F1".into(), 10.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 48.into(), 760.into()],
            ),
            Operation::new("Tj", vec![hex_str(vec![0x00, 0x10])]),
            Operation::new("Tf", vec!["F2".into(), 10.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 92.into(), 760.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("(VAT)")]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 160.into(), 760.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("12,450.00")]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 245.into(), 760.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("+12.5%")]),
            // Row 1 (y = 746 — compact 14pt row spacing must NOT merge with Row 0!)
            Operation::new("Tf", vec!["F1".into(), 10.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 48.into(), 746.into()],
            ),
            Operation::new("Tj", vec![hex_str(vec![0x00, 0x11])]),
            Operation::new("Tf", vec!["F2".into(), 10.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 92.into(), 746.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("(NPR)")]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 182.into(), 746.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("450.00")]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 250.into(), 746.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("+4.0%")]),
            Operation::new("ET", vec![]),
        ],
    };
    let content_id = doc.add_object(Stream::new(Dictionary::new(), ops.encode().unwrap()));

    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => content_id,
        "Resources" => dictionary! {
            "Font" => dictionary! {
                "F1" => kalimati_id,
                "F2" => helv_id,
            },
        },
        "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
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

    let pdf = save_doc(&mut doc);
    let extracted = extract_document_from_bytes(&pdf, None).expect("extract dense table");
    let texts: Vec<&str> = extracted.pages[0]
        .blocks
        .iter()
        .map(|b| b.transcoded_text.as_str())
        .collect();
    assert_eq!(
        texts,
        vec![
            "राजस्व (VAT)",
            "12,450.00",
            "+12.5%",
            "खर्च (NPR)",
            "450.00",
            "+4.0%",
        ]
    );
}

