#![forbid(unsafe_code)]

use akshar_pdf::{
    EmbeddedFontBytes, ExportPdfBlock, ExportPdfMode, export_original_ttf_pdf, export_unicode_pdf,
    extract_document_from_bytes, extract_original_ttf_fonts, render_all_pages_png,
    render_block_crop, render_page_png,
};
use akshar_transcode::{
    fuzzy_match_block, lint_unicode_confidence, romanized_to_devanagari, transcode,
    unicode_to_preeti,
};
use akshar_types::{BBox, LegacyFont};
use anyhow::{Context, Result, anyhow, bail};
use flate2::Compression;
use flate2::write::GzEncoder;
use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, Stream, dictionary};
use serde::Serialize;
use std::env;
use std::fs;
use std::hint::black_box;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

const SCHEMA_VERSION: u32 = 1;

/// Synthetic Nepal Rajpatra / legal Preeti line (~108 bytes).
const PREETI_LINE: &str =
    "g]kfn ;/sf/sf] lg0f{o adf]lhd ;Demf}tf kqsf zt{x? kfngf ug'{kg]{5 / sfof{Gjog ldlt @)*!÷)$÷!% af6 x'g]5 .";

/// Synthetic Preeti legal templates used to compose a ~3 KB page and 7-page synthetic PDF.
const PREETI_LEGAL_LINES: &[&str] = &[
    "g]kfn ;/sf/sf] lg0f{o adf]lhd ;Demf}tf kqsf zt{x? kfngf ug'{kg]{5 / sfof{Gjog ldlt @)*!÷)$÷!% af6 x'g]5 .",
    ";jf]{Rr cbfntsf] k/dfb]z adf]lhd ;DalGwt sfof{non] ;dod} clen]v cBfjlws ug'{kg]{ Joj:yf u/]sf] 5 .",
    "g]kfn /fi6« a}+ssf] PsLs[t lgb]{zg adf]lhd k|fylds k'FhL sf]if / ljkGg ju{ shf{ cg'kft sfod ug'{kg]{5 .",
    "d'n'sL b]jfgL ;+lxtf P]g @)&$ sf] bkmf %)$ adf]lhd s/f/sf] kfngf / ;Demf}tf /2 ug]{ k|ls|of :ki6 ul/Psf] 5 .",
    "g]kfn /fhkq v08 &$ ;+Vof !@ df k|sflzt ;\"rgf cg';f/ ;fj{hlgs vl/b P]g adf]lhd af]nkq cfJxfg ul/Psf] 5 .",
    "ljqmL ljqmo ;Demf}tf cg';f/ hUuf wgL k|df0f k'hf{ / dfnkf]t sfof{nosf] lgodfg';f/ bflvn vf/]h x'g]5 .",
    "k|zf;lgs sfof{nosf] lnlvt :jLs[lt ljgf s'g} klg zt{ ;+zf]wg jf kl/jt{g ug{ kfOg] 5}g .",
    "cfly{s jif{ @)*)÷*! sf] n]vfkl/If0f k|ltj]bg ;fwf/0f ;efaf6 cg'df]bg ePkl5 nfu\" x'g]5 .",
];

/// Synthetic inline English citations/terms mixed into PDF pages alongside Preeti spans.
const INLINE_ENGLISH_SPANS: &[&str] = &[
    "Writ No. 079-WO-1024",
    "Nepal Rajpatra Vol. 74",
    "NRB Directive CAR 11.50%",
    "NFRS-9 Tier-1 Ratio",
    "Section 504(2) Schedule-3",
    "Ref. 2081/04/15-A",
];

/// Synthetic Romanized Nepali legal sentence (~108 bytes).
const ROMANIZED_SENTENCE: &str =
    "nepaal sarkaar ko nirnaya bamojim samjhauta patra ka sharta haru paalanaa garnu parnechha miti 2081 saal";

/// Synthetic Unicode Nepali legal block templates (15-20 words each) for fuzzy search corpus.
/// 4 of 20 templates (20%) contain `सम्झौता` so hit rates match realistic legal documents.
const FUZZY_CORPUS_TEMPLATES: &[&str] = &[
    "नेपाल सरकारको निर्णय बमोजिम सम्झौता पत्रका सम्पूर्ण शर्तहरू दुवै पक्षले अनिवार्य रूपमा पालना गर्नुपर्नेछ।",
    "सर्वोच्च अदालतको परमादेश अनुसार सम्बन्धित कार्यालयले समयमै अभिलेख अद्यावधिक गरी प्रतिवेदन पेश गर्नुपर्ने व्यवस्था छ।",
    "नेपाल राष्ट्र बैंकको एकीकृत निर्देशन बमोजिम प्राथमिक पूँजी कोष तथा विपन्न वर्ग कर्जा अनुपात कायम राख्नुपर्नेछ।",
    "मुलुकी देवानी संहिता ऐन २०७४ को दफा ५०४ बमोजिम करारको पालना र सम्झौता कार्यान्वयन प्रक्रिया स्पष्ट गरिएको छ।",
    "नेपाल राजपत्र खण्ड ७४ संख्या १२ मा प्रकाशित सूचना अनुसार सार्वजनिक खरिद ऐन बमोजिम बोलपत्र आह्वान गरिएको छ।",
    "बिक्री वितरण नियम अनुसार जग्गा धनी प्रमाण पुर्जा र मालपोत कार्यालयको प्रक्रिया पूरा गरी दाखिल खारेज हुनेछ।",
    "प्रशासनिक कार्यालयको लिखित स्वीकृति बिना कुनै पनि दफा संशोधन वा परिवर्तन गर्न पाइने छैन भनी उल्लेख छ।",
    "आर्थिक वर्ष २०८०/८१ को लेखापरीक्षण प्रतिवेदन साधारण सभाबाट अनुमोदन भएपछि मात्र औपचारिक रूपमा लागू हुनेछ।",
    "प्रस्तुत सम्झौता मिति २०८१/०४/१५ देखि लागू भई आगामी पाँच वर्षसम्म निरन्तर प्रभावकारी रहने सहमति भएको छ।",
    "कर चुक्ता प्रमाणपत्र तथा स्थायी लेखा नम्बर विवरण सम्बन्धित आन्तरिक राजस्व कार्यालयमा समयमै अद्यावधिक गर्नुपर्नेछ।",
    "उच्च अदालत पाटनको आदेश बमोजिम निवेदकको माग दाबी उपर कानून बमोजिम पुनः मूल्याङ्कन गरी निर्णय दिनुपर्नेछ।",
    "स्थानीय सरकार सञ्चालन ऐन अनुसार वडा कार्यालयबाट सिफारिस प्राप्त भएपछि मात्र निर्माण इजाजत जारी गरिनेछ।",
    "कम्पनी रजिष्ट्रारको कार्यालयमा दर्ता भएको प्रबन्धपत्र तथा नियमावली बमोजिम सञ्चालक समितिको बैठक बस्नेछ।",
    "दुवै पक्षबीच भएको सहमति र सम्झौता अनुसार किस्ताबन्दी भुक्तानी तालिका प्रत्येक त्रैमासिक अन्त्यमा मिलान गरिनेछ।",
    "सार्वजनिक निकायले खरिद कार्य गर्दा प्रतिस्पर्धा पारदर्शिता र मितव्ययिताका आधारभूत सिद्धान्त पालना गर्नुपर्नेछ।",
    "भूमि व्यवस्था तथा अभिलेख विभागको परिपत्र अनुसार कित्ताकाट तथा नक्सा अद्यावधिक कार्य डिजिटल प्रणालीबाट हुनेछ।",
    "बैंक तथा वित्तीय संस्था सम्बन्धी ऐन अनुसार निक्षेप सुरक्षा र तरलता अनुपात मासिक रूपमा अनुगमन गरिनेछ।",
    "कानूनी सल्लाहकारको राय सुझाव सहित मस्यौदा तयार पारी मन्त्रालयको स्वीकृतिका लागि पेश गर्ने निर्णय गरियो।",
    "बीमा प्राधिकरणको मापदण्ड अनुसार जोखिम मूल्याङ्कन तथा दाबी भुक्तानी प्रक्रिया पन्ध्र कार्यदिन भित्र टुङ्ग्याइनेछ।",
    "उपभोक्ता संरक्षण ऐन बमोजिम वस्तु तथा सेवाको गुणस्तर मापदण्ड स्पष्ट रूपमा लेबलमा उल्लेख गर्नुपर्ने व्यवस्था छ।",
];

#[derive(Debug, Serialize)]
struct BenchReport {
    schema_version: u32,
    git_sha: String,
    rustc_version: String,
    os: &'static str,
    arch: &'static str,
    metrics: BenchMetrics,
}

#[derive(Debug, Serialize)]
struct BenchMetrics {
    transcode_preeti_line_us: f64,
    transcode_preeti_page_us: f64,
    transcode_preeti_mb_s: f64,
    unicode_to_preeti_page_us: f64,
    unicode_to_preeti_mb_s: f64,
    romanized_sentence_us: f64,
    lint_confidence_line_us: f64,
    fuzzy_search_1k_ms: f64,
    fuzzy_search_8k_ms: f64,
    pdf_extract_7p_ms: f64,
    pdf_render_150dpi_1p_ms: f64,
    pdf_render_150dpi_7p_par_ms: f64,
    pdf_crop_300dpi_ms: f64,
    pdf_export_unicode_7p_ms: f64,
    pdf_export_orig_ttf_7p_ms: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    static_wasm_raw_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    static_wasm_gzip_bytes: Option<u64>,
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("akshar-bench sits inside crates/akshar-bench")
        .to_path_buf()
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Run `warmup` unmeasured iterations, then collect `samples` measurements where each sample
/// executes `inner_iters` repetitions, returning the **median** per-iteration duration.
fn measure_median<F, R>(warmup: usize, samples: usize, inner_iters: usize, mut f: F) -> Duration
where
    F: FnMut() -> R,
{
    assert!(samples > 0 && inner_iters > 0);
    for _ in 0..warmup {
        black_box(f());
    }
    let mut times_ns = Vec::with_capacity(samples);
    for _ in 0..samples {
        let start = Instant::now();
        for _ in 0..inner_iters {
            black_box(f());
        }
        let elapsed = start.elapsed();
        times_ns.push(elapsed.as_secs_f64() * 1e9 / inner_iters as f64);
    }
    times_ns.sort_by(|a, b| a.total_cmp(b));
    let mid = samples / 2;
    let median_ns = if samples % 2 == 1 {
        times_ns[mid]
    } else {
        (times_ns[mid - 1] + times_ns[mid]) * 0.5
    };
    Duration::from_secs_f64((median_ns / 1e9).max(0.0))
}

fn build_preeti_page() -> String {
    let mut page = String::with_capacity(3200);
    for idx in 0..28 {
        if idx > 0 {
            page.push('\n');
        }
        page.push_str(PREETI_LEGAL_LINES[idx % PREETI_LEGAL_LINES.len()]);
    }
    page
}

fn build_fuzzy_corpus(count: usize) -> Vec<String> {
    (0..count)
        .map(|i| {
            let tmpl = FUZZY_CORPUS_TEMPLATES[i % FUZZY_CORPUS_TEMPLATES.len()];
            format!("दफा {} - {}", i + 1, tmpl)
        })
        .collect()
}

fn load_embedded_fonts(root: &Path) -> Result<EmbeddedFontBytes> {
    let fonts_dir = root.join("assets/fonts");
    let read_font = |name: &str| -> Result<Arc<Vec<u8>>> {
        let p = fonts_dir.join(name);
        let bytes = fs::read(&p).with_context(|| format!("failed to read font {}", p.display()))?;
        Ok(Arc::new(bytes))
    };
    Ok(EmbeddedFontBytes {
        devanagari_regular: read_font("NotoSansDevanagari-Regular.ttf")?,
        devanagari_bold: read_font("NotoSansDevanagari-Bold.ttf")?,
        latin_regular: read_font("NotoSans-Regular.ttf")?,
        latin_bold: read_font("NotoSans-Bold.ttf")?,
    })
}

/// Build a deterministic synthetic 7-page Preeti + English PDF in pure Rust with `lopdf`,
/// embedding OFL-1.1 `NotoSans-Regular.ttf` as `/FontFile2` under `/BaseFont /ABCDEF+Preeti`
/// plus `Helvetica` and `2 Tr` faux-bold headings so `extract_document_from_bytes`,
/// `hayro` rendering, `extract_original_ttf_fonts`, and `krilla` export all exercise real paths.
fn build_synthetic_7p_pdf(ttf_bytes: &[u8]) -> Result<Vec<u8>> {
    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();

    let font_stream_id = doc.add_object(Stream::new(
        dictionary! {
            "Length1" => ttf_bytes.len() as i64,
        },
        ttf_bytes.to_vec(),
    ));

    let font_descriptor_id = doc.add_object(dictionary! {
        "Type" => "FontDescriptor",
        "FontName" => "ABCDEF+Preeti",
        "Flags" => 32,
        "FontBBox" => vec![(-200).into(), (-250).into(), 1000.into(), 950.into()],
        "ItalicAngle" => 0,
        "Ascent" => 900,
        "Descent" => -220,
        "CapHeight" => 720,
        "StemV" => 80,
        "FontFile2" => font_stream_id,
    });

    let widths: Vec<Object> = (32..=126).map(|_| Object::Integer(550)).collect();
    let preeti_font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "TrueType",
        "BaseFont" => "ABCDEF+Preeti",
        "FirstChar" => 32,
        "LastChar" => 126,
        "Widths" => widths,
        "FontDescriptor" => font_descriptor_id,
        "Encoding" => "WinAnsiEncoding",
    });

    let helv_font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });

    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! {
            "F1" => preeti_font_id,
            "F2" => helv_font_id,
        },
    });

    let mut page_ids = Vec::with_capacity(7);
    for page_idx in 0..7usize {
        let mut ops = Vec::with_capacity(140);
        ops.push(Operation::new("BT", vec![]));

        // Heading line with 2 Tr faux-bold in Preeti + inline English citation
        ops.push(Operation::new("Tr", vec![2.into()]));
        ops.push(Operation::new("Tf", vec!["F1".into(), 14.into()]));
        ops.push(Operation::new(
            "Tm",
            vec![1.into(), 0.into(), 0.into(), 1.into(), 64.into(), 786.into()],
        ));
        ops.push(Operation::new(
            "Tj",
            vec![Object::string_literal("g]kfn ;/sf/ — g]kfn /fhkq ;\"rgf")],
        ));

        ops.push(Operation::new("Tr", vec![0.into()]));
        ops.push(Operation::new("Tf", vec!["F2".into(), 11.into()]));
        ops.push(Operation::new(
            "Tm",
            vec![1.into(), 0.into(), 0.into(), 1.into(), 340.into(), 786.into()],
        ));
        let citation = format!(
            "{} (Page {})",
            INLINE_ENGLISH_SPANS[page_idx % INLINE_ENGLISH_SPANS.len()],
            page_idx + 1
        );
        ops.push(Operation::new("Tj", vec![Object::string_literal(citation)]));

        // 29 body lines per page (30 blocks/page => ~210 blocks total)
        for line_idx in 0..29usize {
            let y = 758 - (line_idx as i64) * 24;
            let preeti_text =
                PREETI_LEGAL_LINES[(page_idx * 5 + line_idx) % PREETI_LEGAL_LINES.len()];
            // Keep ASCII-safe slice for WinAnsi TrueType stream
            let ascii_preeti: String = preeti_text
                .chars()
                .map(|c| if c == '÷' { '/' } else { c })
                .collect();

            if line_idx % 7 == 0 {
                // Occasional faux-bold subheading
                ops.push(Operation::new("Tr", vec![2.into()]));
            } else {
                ops.push(Operation::new("Tr", vec![0.into()]));
            }
            ops.push(Operation::new("Tf", vec!["F1".into(), 12.into()]));
            ops.push(Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 64.into(), y.into()],
            ));
            ops.push(Operation::new(
                "Tj",
                vec![Object::string_literal(ascii_preeti)],
            ));

            if line_idx % 4 == 2 {
                ops.push(Operation::new("Tr", vec![0.into()]));
                ops.push(Operation::new("Tf", vec!["F2".into(), 10.into()]));
                ops.push(Operation::new(
                    "Tm",
                    vec![1.into(), 0.into(), 0.into(), 1.into(), 430.into(), y.into()],
                ));
                let en = INLINE_ENGLISH_SPANS[(page_idx + line_idx) % INLINE_ENGLISH_SPANS.len()];
                ops.push(Operation::new("Tj", vec![Object::string_literal(en)]));
            }
        }

        ops.push(Operation::new("ET", vec![]));
        let content_bytes = Content { operations: ops }
            .encode()
            .context("failed to encode synthetic PDF content stream")?;
        let content_id = doc.add_object(Stream::new(Dictionary::new(), content_bytes));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content_id,
            "Resources" => resources_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
        });
        page_ids.push(page_id);
    }

    let kids: Vec<Object> = page_ids.iter().copied().map(Object::Reference).collect();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => page_ids.len() as i64,
        }),
    );

    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);

    let mut out = Vec::new();
    doc.save_to(&mut out)
        .context("failed to serialize synthetic 7-page PDF")?;
    Ok(out)
}

fn find_static_wasm_file(root: &Path) -> Result<Option<PathBuf>> {
    let dist_dir = root.join("target/static-dist");
    if !dist_dir.is_dir() {
        return Ok(None);
    }
    let mut candidates: Vec<(SystemTime, PathBuf)> = Vec::new();
    for entry in fs::read_dir(&dist_dir)
        .with_context(|| format!("failed to read {}", dist_dir.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        if path.is_file()
            && path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with("_bg.wasm"))
        {
            let mtime = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            candidates.push((mtime, path));
        }
    }
    candidates.sort_by_key(|(mtime, _)| *mtime);
    Ok(candidates.pop().map(|(_, p)| p))
}

fn measure_wasm_sizes(wasm_path: &Path) -> Result<(u64, u64)> {
    let raw = fs::read(wasm_path)
        .with_context(|| format!("failed to read wasm binary {}", wasm_path.display()))?;
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(&raw)
        .context("failed to gzip-compress wasm binary")?;
    let gz = encoder
        .finish()
        .context("failed to finalize gzip stream for wasm binary")?;
    Ok((raw.len() as u64, gz.len() as u64))
}

fn capture_cmd_stdout(root: &Path, bin: &str, args: &[&str]) -> String {
    Command::new(bin)
        .current_dir(root)
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.2} MiB ({bytes} B)", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KiB ({bytes} B)", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn print_markdown_table(report: &BenchReport) {
    let m = &report.metrics;
    println!("### `akshar` Benchmark Results");
    println!();
    println!(
        "- **Commit:** `{}` | **Rust:** `{}` | **Target:** `{}/{}`",
        report.git_sha, report.rustc_version, report.os, report.arch
    );
    println!();
    println!("| Metric | Value | Unit |");
    println!("| :--- | ---: | :--- |");
    println!(
        "| `transcode_preeti_line_us` | {:.2} | µs |",
        m.transcode_preeti_line_us
    );
    println!(
        "| `transcode_preeti_page_us` | {:.2} | µs |",
        m.transcode_preeti_page_us
    );
    println!(
        "| `transcode_preeti_mb_s` | {:.2} | MB/s |",
        m.transcode_preeti_mb_s
    );
    println!(
        "| `unicode_to_preeti_page_us` | {:.2} | µs |",
        m.unicode_to_preeti_page_us
    );
    println!(
        "| `unicode_to_preeti_mb_s` | {:.2} | MB/s |",
        m.unicode_to_preeti_mb_s
    );
    println!(
        "| `romanized_sentence_us` | {:.2} | µs |",
        m.romanized_sentence_us
    );
    println!(
        "| `lint_confidence_line_us` | {:.2} | µs |",
        m.lint_confidence_line_us
    );
    println!("| `fuzzy_search_1k_ms` | {:.2} | ms |", m.fuzzy_search_1k_ms);
    println!("| `fuzzy_search_8k_ms` | {:.2} | ms |", m.fuzzy_search_8k_ms);
    println!("| `pdf_extract_7p_ms` | {:.2} | ms |", m.pdf_extract_7p_ms);
    println!(
        "| `pdf_render_150dpi_1p_ms` | {:.2} | ms |",
        m.pdf_render_150dpi_1p_ms
    );
    println!(
        "| `pdf_render_150dpi_7p_par_ms` | {:.2} | ms |",
        m.pdf_render_150dpi_7p_par_ms
    );
    println!("| `pdf_crop_300dpi_ms` | {:.2} | ms |", m.pdf_crop_300dpi_ms);
    println!(
        "| `pdf_export_unicode_7p_ms` | {:.2} | ms |",
        m.pdf_export_unicode_7p_ms
    );
    println!(
        "| `pdf_export_orig_ttf_7p_ms` | {:.2} | ms |",
        m.pdf_export_orig_ttf_7p_ms
    );
    if let Some(raw) = m.static_wasm_raw_bytes {
        println!("| `static_wasm_raw_bytes` | {} | bytes |", format_bytes(raw));
    }
    if let Some(gz) = m.static_wasm_gzip_bytes {
        println!("| `static_wasm_gzip_bytes` | {} | bytes |", format_bytes(gz));
    }
}

fn main() -> Result<()> {
    let mut json_out: Option<PathBuf> = None;
    let mut require_wasm = false;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--json" {
            let val = args.next().context("missing value after `--json`")?;
            json_out = Some(PathBuf::from(val));
        } else if let Some(val) = arg.strip_prefix("--json=") {
            json_out = Some(PathBuf::from(val));
        } else if arg == "--require-wasm" {
            require_wasm = true;
        } else {
            bail!("unknown argument for `akshar-bench`: {arg}");
        }
    }

    let root = workspace_root();
    let fonts = load_embedded_fonts(&root)?;

    // 1. Transcode, reverse, romanized, and confidence linter workloads
    let preeti_page = build_preeti_page();
    let unicode_line = transcode(PREETI_LINE, LegacyFont::Preeti);
    let unicode_page = transcode(&preeti_page, LegacyFont::Preeti);

    let transcode_line_dur = measure_median(50, 31, 25, || {
        transcode(black_box(PREETI_LINE), LegacyFont::Preeti)
    });
    let transcode_preeti_line_us = transcode_line_dur.as_secs_f64() * 1e6;

    let transcode_page_dur = measure_median(10, 21, 2, || {
        transcode(black_box(&preeti_page), LegacyFont::Preeti)
    });
    let transcode_preeti_page_us = transcode_page_dur.as_secs_f64() * 1e6;
    let transcode_preeti_mb_s = (preeti_page.len() as f64) / transcode_preeti_page_us.max(1e-9);

    let rev_page_dur = measure_median(20, 31, 10, || {
        unicode_to_preeti(black_box(&unicode_page))
    });
    let unicode_to_preeti_page_us = rev_page_dur.as_secs_f64() * 1e6;
    let unicode_to_preeti_mb_s = (unicode_page.len() as f64) / unicode_to_preeti_page_us.max(1e-9);

    let romanized_dur = measure_median(50, 31, 50, || {
        romanized_to_devanagari(black_box(ROMANIZED_SENTENCE))
    });
    let romanized_sentence_us = romanized_dur.as_secs_f64() * 1e6;

    let lint_dur = measure_median(50, 31, 100, || {
        lint_unicode_confidence(black_box(&unicode_line))
    });
    let lint_confidence_line_us = lint_dur.as_secs_f64() * 1e6;

    // 2. Fuzzy search over synthetic Nepali legal corpus (1k and 8k blocks)
    //    Measures mean per-query latency across Romanized `samjhauta` and Devanagari `सम्झौता`.
    let corpus_8k = build_fuzzy_corpus(8_000);
    let corpus_1k = &corpus_8k[..1_000];
    let run_fuzzy_pair = |blocks: &[String]| -> usize {
        let mut hits = 0usize;
        for q in ["samjhauta", "सम्झौता"] {
            for b in blocks {
                if fuzzy_match_block(black_box(q), black_box(b)).is_some() {
                    hits += 1;
                }
            }
        }
        hits
    };
    let hits_1k = run_fuzzy_pair(corpus_1k);
    if hits_1k == 0 {
        bail!("synthetic fuzzy search corpus produced zero hits");
    }

    let fuzzy_1k_dur = measure_median(2, 11, 1, || run_fuzzy_pair(corpus_1k));
    let fuzzy_search_1k_ms = (fuzzy_1k_dur.as_secs_f64() * 1e3) / 2.0;

    let fuzzy_8k_dur = measure_median(1, 7, 1, || run_fuzzy_pair(&corpus_8k));
    let fuzzy_search_8k_ms = (fuzzy_8k_dur.as_secs_f64() * 1e3) / 2.0;

    // 3. Synthetic 7-page Preeti + English PDF pipeline benchmarks
    let pdf_7p = build_synthetic_7p_pdf(&fonts.latin_regular)?;
    let orig_bundle = extract_original_ttf_fonts(&pdf_7p);
    if orig_bundle.legacy_preeti_regular.is_none() {
        bail!("synthetic 7-page PDF did not yield a recoverable embedded Preeti TTF");
    }

    let extracted_once = extract_document_from_bytes(&pdf_7p, None)
        .context("failed to extract synthetic 7-page PDF")?;
    if extracted_once.page_count != 7 {
        bail!(
            "expected 7 extracted pages from synthetic PDF, got {}",
            extracted_once.page_count
        );
    }

    let export_blocks: Vec<ExportPdfBlock> = extracted_once
        .pages
        .iter()
        .flat_map(|page| {
            page.blocks.iter().map(move |b| ExportPdfBlock {
                page_number: page.page_number,
                nepali: b.transcoded_text.clone(),
                english: None,
                bbox: Some(b.bbox),
                page_width_pt: Some(page.width_pt),
                page_height_pt: Some(page.height_pt),
                style: Some(b.style.clone()),
            })
        })
        .collect();
    if export_blocks.is_empty() {
        bail!("synthetic 7-page PDF produced zero extracted blocks");
    }

    let crop_bbox = extracted_once
        .pages
        .first()
        .and_then(|p| p.blocks.first())
        .map(|b| b.bbox)
        .unwrap_or_else(|| BBox::clamped(0.1, 0.05, 0.9, 0.12));

    let pdf_extract_dur = measure_median(2, 9, 1, || {
        extract_document_from_bytes(black_box(&pdf_7p), None).expect("extract succeeds")
    });
    let pdf_extract_7p_ms = pdf_extract_dur.as_secs_f64() * 1e3;

    let pdf_render_1p_dur = measure_median(1, 7, 1, || {
        render_page_png(black_box(&pdf_7p), 1, 150.0).expect("render 1p succeeds")
    });
    let pdf_render_150dpi_1p_ms = pdf_render_1p_dur.as_secs_f64() * 1e3;

    let pdf_render_7p_dur = measure_median(1, 7, 1, || {
        render_all_pages_png(black_box(&pdf_7p), 150.0).expect("render 7p par succeeds")
    });
    let pdf_render_150dpi_7p_par_ms = pdf_render_7p_dur.as_secs_f64() * 1e3;

    let pdf_crop_dur = measure_median(1, 7, 1, || {
        render_block_crop(black_box(&pdf_7p), 1, crop_bbox, 0.015, 300.0)
            .expect("render crop succeeds")
    });
    let pdf_crop_300dpi_ms = pdf_crop_dur.as_secs_f64() * 1e3;

    let pdf_export_unicode_dur = measure_median(1, 7, 1, || {
        export_unicode_pdf(
            "Synthetic Legal Benchmark",
            black_box(&export_blocks),
            ExportPdfMode::Nepali,
            &fonts,
        )
        .expect("export unicode pdf succeeds")
    });
    let pdf_export_unicode_7p_ms = pdf_export_unicode_dur.as_secs_f64() * 1e3;

    let pdf_export_orig_ttf_dur = measure_median(1, 7, 1, || {
        export_original_ttf_pdf(
            black_box(&pdf_7p),
            "Synthetic Legal Benchmark",
            black_box(&export_blocks),
            &fonts,
        )
        .expect("export original ttf pdf succeeds")
    });
    let pdf_export_orig_ttf_7p_ms = pdf_export_orig_ttf_dur.as_secs_f64() * 1e3;

    // 4. Optional static Wasm bundle size measurement
    let wasm_path = find_static_wasm_file(&root)?;
    let (static_wasm_raw_bytes, static_wasm_gzip_bytes) = match wasm_path {
        Some(path) => {
            let (raw, gz) = measure_wasm_sizes(&path)?;
            (Some(raw), Some(gz))
        }
        None if require_wasm => {
            return Err(anyhow!(
                "--include-wasm was requested, but no `target/static-dist/*_bg.wasm` artifact was found"
            ));
        }
        None => (None, None),
    };

    let report = BenchReport {
        schema_version: SCHEMA_VERSION,
        git_sha: capture_cmd_stdout(&root, "git", &["rev-parse", "--short=12", "HEAD"]),
        rustc_version: capture_cmd_stdout(&root, "rustc", &["--version"]),
        os: env::consts::OS,
        arch: env::consts::ARCH,
        metrics: BenchMetrics {
            transcode_preeti_line_us: round2(transcode_preeti_line_us),
            transcode_preeti_page_us: round2(transcode_preeti_page_us),
            transcode_preeti_mb_s: round2(transcode_preeti_mb_s),
            unicode_to_preeti_page_us: round2(unicode_to_preeti_page_us),
            unicode_to_preeti_mb_s: round2(unicode_to_preeti_mb_s),
            romanized_sentence_us: round2(romanized_sentence_us),
            lint_confidence_line_us: round2(lint_confidence_line_us),
            fuzzy_search_1k_ms: round2(fuzzy_search_1k_ms),
            fuzzy_search_8k_ms: round2(fuzzy_search_8k_ms),
            pdf_extract_7p_ms: round2(pdf_extract_7p_ms),
            pdf_render_150dpi_1p_ms: round2(pdf_render_150dpi_1p_ms),
            pdf_render_150dpi_7p_par_ms: round2(pdf_render_150dpi_7p_par_ms),
            pdf_crop_300dpi_ms: round2(pdf_crop_300dpi_ms),
            pdf_export_unicode_7p_ms: round2(pdf_export_unicode_7p_ms),
            pdf_export_orig_ttf_7p_ms: round2(pdf_export_orig_ttf_7p_ms),
            static_wasm_raw_bytes,
            static_wasm_gzip_bytes,
        },
    };

    if let Some(path) = json_out {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create directory {}", parent.display()))?;
        }
        let json = serde_json::to_string_pretty(&report)
            .context("failed to serialize benchmark report as JSON")?;
        fs::write(&path, format!("{json}\n"))
            .with_context(|| format!("failed to write benchmark JSON to {}", path.display()))?;
    }

    print_markdown_table(&report);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_pdf_extracts_and_recovers_ttf() {
        let root = workspace_root();
        let fonts = load_embedded_fonts(&root).expect("fonts load");
        let pdf = build_synthetic_7p_pdf(&fonts.latin_regular).expect("synthetic pdf builds");
        let doc = extract_document_from_bytes(&pdf, None).expect("extract succeeds");
        assert_eq!(doc.page_count, 7);
        assert!(doc.pages.iter().all(|p| !p.blocks.is_empty()));
        let bundle = extract_original_ttf_fonts(&pdf);
        assert!(bundle.legacy_preeti_regular.is_some());
    }

    #[test]
    fn synthetic_fuzzy_corpus_matches_romanized_and_devanagari() {
        let corpus = build_fuzzy_corpus(100);
        let rom_hits = corpus
            .iter()
            .filter(|b| fuzzy_match_block("samjhauta", b).is_some())
            .count();
        let dev_hits = corpus
            .iter()
            .filter(|b| fuzzy_match_block("सम्झौता", b).is_some())
            .count();
        assert_eq!(rom_hits, 20);
        assert_eq!(dev_hits, 20);
    }
}
