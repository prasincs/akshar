use akshar_cli::assets::{embedded_extra_script_fonts, embedded_font_bytes};
use akshar_cli::corpus::fetch_corpus;
use akshar_cli::db::Database;
use akshar_cli::export_feedback::{FeedbackTarget, export_feedback};
use akshar_cli::server::{AppState, build_router};
use akshar_pdf::{
    DocumentVisualReport, ExportPdfBlock, ExportPdfMode, VisualReportStatus, VisualVerdict,
    VisualVerifyConfig, export_unicode_pdf_with_scripts, extract_document_from_bytes, verify_document_visually,
};
use akshar_transcode::{GrammarMode, GrammarReport, check_nepali_grammar};
use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use std::fs;
use std::io::Read;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tracing_subscriber::EnvFilter;

mod fill_command;

#[derive(Parser)]
#[command(
    name = "akshar",
    version = akshar_types::BUILD_VERSION,
    long_version = akshar_types::BUILD_LONG_VERSION,
    about = "100% Pure-Rust Nepali PDF & Image Converter, Wasm UI, CLI & Crowd-RLHF Engine"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Launch the local private workbench (default) or public crowd-verification & RLHF Arena (`--public-corpus`)
    Serve {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 3000)]
        port: u16,
        #[arg(long, default_value = "./akshar-data")]
        data_dir: PathBuf,
        #[arg(long, default_value_t = false)]
        public_corpus: bool,
    },
    /// Headless batch PDF & image converter for pipelines and CI
    Convert {
        /// Input PDF or JPG/PNG image file path
        input: PathBuf,
        /// Output file path (prints to stdout for text formats if omitted)
        #[arg(short = 'o', long = "output")]
        output: Option<PathBuf>,
        /// Output format: md, txt, json, pdf
        #[arg(long, value_enum, default_value_t = ConvertFormat::Md)]
        format: ConvertFormat,
    },
    /// Add answers to the original PDF without reconstructing its pages
    Fill {
        /// Original PDF to preserve
        input: PathBuf,
        /// JSON field rectangles, text, and optional styling
        #[arg(long)]
        answers: PathBuf,
        /// New filled PDF; existing files are never overwritten
        #[arg(short = 'o', long)]
        output: PathBuf,
        /// Optional JSON fill report (new file)
        #[arg(long)]
        report: Option<PathBuf>,
        /// Optional PNG preview of the first page, up to 144 DPI (new file)
        #[arg(long)]
        preview: Option<PathBuf>,
    },
    /// Download and SHA-256-verify public-domain Nepali legal/regulatory PDFs
    FetchCorpus {
        #[arg(long, default_value = "./corpus_manifest.json")]
        manifest: PathBuf,
        #[arg(long, default_value = "./target/corpus-cache")]
        out_dir: PathBuf,
    },
    /// Export verified human edits as Rust regression tests or Hugging Face multimodal preference datasets
    ExportFeedback {
        #[arg(long, value_enum)]
        target: ExportTargetArg,
        #[arg(short = 'o', long = "output")]
        out_dir: PathBuf,
        #[arg(long, default_value = "./akshar-data")]
        data_dir: PathBuf,
    },
    /// Visually compare a parsed PDF against the original rendered PDF (human-readability & semantic check)
    VerifyVisual {
        /// Input PDF file path
        input: PathBuf,
        /// Optional 1-based page list or ranges (e.g. "1,2,5-8"; omit for all pages)
        #[arg(long)]
        pages: Option<String>,
        /// Maximum blocks to evaluate per page (omit for all blocks)
        #[arg(long)]
        max_blocks_per_page: Option<usize>,
        /// Rasterization DPI for visual comparison
        #[arg(long, default_value_t = 180.0)]
        dpi: f32,
        /// Minimum mean visual score required to exit 0
        #[arg(long, default_value_t = 0.62)]
        min_score: f32,
        /// Optional path to write JSON metrics report
        #[arg(long)]
        json_out: Option<PathBuf>,
        /// Optional path to write self-contained side-by-side HTML visual diff report
        #[arg(long)]
        report_html: Option<PathBuf>,
    },
    /// Filter and flag Nepali orthotactic and grammar defects in a PDF, text file, or stdin (`-`)
    CheckGrammar {
        /// Input PDF, text/markdown file path, or `-` to read UTF-8 text from stdin
        input: PathBuf,
        /// Strictness mode: editorial (legal-doc safe default) or strict
        #[arg(long, value_enum, default_value_t = GrammarModeArg::Editorial)]
        mode: GrammarModeArg,
        /// Engine: orthotactics (built-in, default), varnavinyas, or both (latter two require `--features varnavinyas`)
        #[arg(long, value_enum, default_value_t = GrammarEngineArg::Orthotactics)]
        engine: GrammarEngineArg,
        /// Filter output items: all, flagged, clean, or errors
        #[arg(long, value_enum, default_value_t = GrammarFilterArg::Flagged)]
        filter: GrammarFilterArg,
        /// Output format: text or json
        #[arg(long, value_enum, default_value_t = GrammarFormatArg::Text)]
        format: GrammarFormatArg,
        /// Exit non-zero if any `Error`-severity defect is found
        #[arg(long, default_value_t = false)]
        fail_on_error: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum GrammarModeArg {
    Editorial,
    Strict,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum GrammarEngineArg {
    Orthotactics,
    Varnavinyas,
    Both,
}

#[derive(Clone, Copy, ValueEnum)]
enum GrammarFilterArg {
    All,
    Flagged,
    Clean,
    Errors,
}

#[derive(Clone, Copy, ValueEnum)]
enum GrammarFormatArg {
    Text,
    Json,
}

#[derive(Clone, Copy, ValueEnum)]
enum ConvertFormat {
    Md,
    Txt,
    Json,
    Pdf,
}

#[derive(Clone, Copy, ValueEnum)]
enum ExportTargetArg {
    #[value(name = "rust-tests")]
    RustTests,
    #[value(name = "hf-preference")]
    HfPreference,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    match cli.command {
        Commands::Serve {
            host,
            port,
            data_dir,
            public_corpus,
        } => {
            let admin_token = std::env::var("AKSHAR_ADMIN_TOKEN")
                .ok()
                .filter(|s| !s.trim().is_empty());
            let state = Arc::new(AppState::new(data_dir.clone(), public_corpus, admin_token)?);
            let app = build_router(state);
            let addr: SocketAddr = format!("{host}:{port}")
                .parse()
                .context("invalid --host / --port")?;
            let listener = tokio::net::TcpListener::bind(addr).await?;
            let mode = if public_corpus {
                "PUBLIC-CORPUS & CROWD-RLHF ARENA"
            } else {
                "PRIVATE WORKBENCH"
            };
            tracing::info!(
                "akshar {} listening on http://{addr} [{mode}] (data_dir={})",
                akshar_types::BUILD_DISPLAY,
                data_dir.display()
            );
            axum::serve(listener, app).await?;
        }
        Commands::Convert {
            input,
            output,
            format,
        } => {
            let raw_bytes = fs::read(&input)
                .with_context(|| format!("failed to read {}", input.display()))?;
            let is_image_input = akshar_pdf::is_supported_image_bytes(&raw_bytes);
            let pdf_bytes = if is_image_input {
                let (wrapped, _crop) = akshar_pdf::image_to_single_page_pdf(
                    &raw_bytes,
                    Some(akshar_types::AutoCropMode::Sheet),
                    None,
                    0,
                )
                .with_context(|| format!("failed to auto-crop image {}", input.display()))?;
                wrapped
            } else {
                raw_bytes
            };

            if is_image_input && matches!(format, ConvertFormat::Pdf) {
                let Some(out_path) = output else {
                    bail!("--output <path.pdf> is required when --format pdf");
                };
                fs::write(&out_path, &pdf_bytes)?;
                println!("Wrote auto-cropped archival PDF to {}", out_path.display());
                return Ok(());
            }

            if is_image_input {
                eprintln!(
                    "[note] {} is a raster image without an embedded text layer; OCR is not bundled in `akshar convert`. Use `--format pdf` for archival PDF wrapping, or run OCR via `containers/tesseract-ocr` / Vision OCR.",
                    input.display()
                );
            }

            let extracted = extract_document_from_bytes(&pdf_bytes, None)?;
            let title = input
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("document.pdf");

            match format {
                ConvertFormat::Pdf => {
                    let Some(out_path) = output else {
                        bail!("--output <path.pdf> is required when --format pdf");
                    };
                    let blocks: Vec<ExportPdfBlock> = extracted
                        .pages
                        .iter()
                        .flat_map(|p| {
                            let pw = p.width_pt;
                            let ph = p.height_pt;
                            p.blocks.iter().map(move |b| ExportPdfBlock {
                                page_number: p.page_number,
                                nepali: b.transcoded_text.clone(),
                                english: None,
                                bbox: Some(b.bbox),
                                page_width_pt: Some(pw),
                                page_height_pt: Some(ph),
                                style: Some(b.style.clone()),
                            })
                        })
                        .collect();
                    let fonts = embedded_font_bytes()?;
                    let bytes = export_unicode_pdf_with_scripts(
                        title,
                        &blocks,
                        ExportPdfMode::Nepali,
                        &fonts,
                        &embedded_extra_script_fonts()?,
                    )?;
                    fs::write(&out_path, bytes)?;
                    println!("Wrote shaped Unicode PDF to {}", out_path.display());
                }
                ConvertFormat::Json => {
                    let payload = serde_json::json!({
                        "filename": title,
                        "page_count": extracted.page_count,
                        "bs_dates": extracted.bs_dates,
                        "pages": extracted.pages.iter().map(|p| serde_json::json!({
                            "page_number": p.page_number,
                            "extraction_mode": p.extraction_mode,
                            "font_audit": p.font_audit,
                            "blocks": p.blocks.iter().map(|b| serde_json::json!({
                                "block_order": b.block_order,
                                "bbox": b.bbox,
                                "font_name": b.font_name,
                                "font_fingerprint": b.font_fingerprint,
                                "raw_text": b.raw_text,
                                "unicode_text": b.transcoded_text,
                                "style": b.style,
                                "confidence": b.confidence,
                            })).collect::<Vec<_>>()
                        })).collect::<Vec<_>>()
                    });
                    let text = serde_json::to_string_pretty(&payload)?;
                    write_text_output(output.as_deref(), &text)?;
                }
                ConvertFormat::Txt => {
                    let mut out = String::new();
                    for p in &extracted.pages {
                        for b in &p.blocks {
                            out.push_str(&b.transcoded_text);
                            out.push('\n');
                        }
                        out.push('\n');
                    }
                    write_text_output(output.as_deref(), &out)?;
                }
                ConvertFormat::Md => {
                    let mut out = format!("# {title}\n\n");
                    if !extracted.bs_dates.is_empty() {
                        out.push_str("**Detected Bikram Sambat Dates:** ");
                        let parts: Vec<String> = extracted
                            .bs_dates
                            .iter()
                            .map(|d| format!("{} ({})", d.raw_bs, d.ad_iso))
                            .collect();
                        out.push_str(&parts.join(", "));
                        out.push_str("\n\n");
                    }
                    for p in &extracted.pages {
                        out.push_str(&format!("## Page {}\n\n", p.page_number));
                        for b in &p.blocks {
                            out.push_str(&b.transcoded_text);
                            out.push_str("\n\n");
                        }
                    }
                    write_text_output(output.as_deref(), &out)?;
                }
            }
        }
        Commands::Fill {
            input,
            answers,
            output,
            report,
            preview,
        } => {
            fill_command::run(
                &input,
                &answers,
                &output,
                report.as_deref(),
                preview.as_deref(),
            )?;
        }
        Commands::FetchCorpus { manifest, out_dir } => {
            fetch_corpus(&manifest, &out_dir).await?;
        }
        Commands::ExportFeedback {
            target,
            out_dir,
            data_dir,
        } => {
            let db = Database::open(&data_dir.join("akshar.sqlite"))?;
            let fb_target = match target {
                ExportTargetArg::RustTests => FeedbackTarget::RustTests,
                ExportTargetArg::HfPreference => FeedbackTarget::HfPreference,
            };
            let summary = export_feedback(&db, fb_target, &out_dir)?;
            println!(
                "Exported {} verified_gold record(s) (fingerprints={}, crops={}) to {}",
                summary.record_count,
                summary.fingerprint_count,
                summary.crop_count,
                out_dir.display()
            );
        }
        Commands::VerifyVisual {
            input,
            pages,
            max_blocks_per_page,
            dpi,
            min_score,
            json_out,
            report_html,
        } => {
            let pdf_bytes = fs::read(&input)
                .with_context(|| format!("failed to read {}", input.display()))?;
            let page_filter = pages.as_deref().map(parse_page_spec).transpose()?;
            let cfg = VisualVerifyConfig {
                dpi,
                pages: page_filter,
                max_blocks_per_page,
                pass_threshold: min_score,
                warn_threshold: (min_score - 0.14).max(0.35),
                include_diff_pngs: report_html.is_some(),
            };
            let fonts = embedded_font_bytes()?;
            let report = verify_document_visually(&pdf_bytes, &fonts, &cfg)?;

            println!(
                "Visual-Semantic Verification: {} | status={} | pages={}/{} | blocks={} (pass={}, warn={}, fail={}) | mean={} min={}",
                input.display(),
                report.status.as_str(),
                report.evaluated_pages,
                report.page_count,
                report.evaluated_blocks,
                report.passed_blocks,
                report.warned_blocks,
                report.failed_blocks,
                fmt_opt_score(report.mean_visual_score),
                fmt_opt_score(report.min_visual_score),
            );
            for p in &report.pages {
                println!(
                    "  p.{:<3} [{} | {}] blocks={} pass={} warn={} fail={} mean={} min={}",
                    p.page_number,
                    p.extraction_mode,
                    p.status.as_str(),
                    p.evaluated_blocks,
                    p.passed_blocks,
                    p.warned_blocks,
                    p.failed_blocks,
                    fmt_opt_score(p.mean_visual_score),
                    fmt_opt_score(p.min_visual_score)
                );
                for b in &p.blocks {
                    if b.verdict == VisualVerdict::Fail {
                        let preview: String = b.parsed_text.chars().take(60).collect();
                        println!(
                            "    FAIL p.{}#{} score={:.3} (shape={:.2} zone={:.2} gap={:.2} asp={:.2}) flags={:?} text={:?}",
                            b.page_number,
                            b.block_order,
                            b.visual_score,
                            b.glyph_shape_score,
                            b.zone_profile_score,
                            b.word_gap_score,
                            b.aspect_score,
                            b.flags,
                            preview
                        );
                    }
                }
            }

            if let Some(json_path) = json_out {
                fs::write(&json_path, serde_json::to_string_pretty(&report)?)
                    .with_context(|| format!("failed to write {}", json_path.display()))?;
                println!("Wrote JSON visual report to {}", json_path.display());
            }
            if let Some(html_path) = report_html {
                let html = render_visual_report_html(&input.display().to_string(), &report);
                fs::write(&html_path, html)
                    .with_context(|| format!("failed to write {}", html_path.display()))?;
                println!("Wrote HTML visual diff report to {}", html_path.display());
            }

            match report.status {
                VisualReportStatus::Pass => {}
                VisualReportStatus::NotEvaluated => {
                    bail!(
                        "visual verification was not evaluated: 0 text blocks found in selected page(s) (blank or image-only PDF)"
                    );
                }
                VisualReportStatus::Fail => {
                    bail!(
                        "mean visual-semantic score {} fell below --min-score {:.3}",
                        fmt_opt_score(report.mean_visual_score),
                        min_score
                    );
                }
            }
        }
        Commands::CheckGrammar {
            input,
            mode,
            engine,
            filter,
            format,
            fail_on_error,
        } => {
            #[derive(serde::Serialize)]
            struct GrammarItem {
                page: Option<usize>,
                block: usize,
                text: String,
                report: GrammarReport,
            }

            if matches!(
                engine,
                GrammarEngineArg::Varnavinyas | GrammarEngineArg::Both
            ) && !cfg!(feature = "varnavinyas")
            {
                bail!(
                    "`--engine varnavinyas|both` requires building with `--features varnavinyas`"
                );
            }

            let gmode = match mode {
                GrammarModeArg::Editorial => GrammarMode::Editorial,
                GrammarModeArg::Strict => GrammarMode::Strict,
            };

            let items: Vec<GrammarItem> = if input.as_os_str() == "-" {
                let mut raw = String::new();
                std::io::stdin()
                    .read_to_string(&mut raw)
                    .context("failed to read stdin")?;
                raw.lines()
                    .enumerate()
                    .filter(|(_, l)| !l.trim().is_empty())
                    .map(|(idx, line)| GrammarItem {
                        page: None,
                        block: idx + 1,
                        text: line.to_string(),
                        report: run_grammar_check(line, gmode, engine),
                    })
                    .collect()
            } else if input
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
            {
                let pdf_bytes = fs::read(&input)
                    .with_context(|| format!("failed to read {}", input.display()))?;
                let extracted = extract_document_from_bytes(&pdf_bytes, None)?;
                let mut out = Vec::new();
                for page in extracted.pages {
                    for blk in page.blocks {
                        let report = run_grammar_check(&blk.transcoded_text, gmode, engine);
                        out.push(GrammarItem {
                            page: Some(page.page_number),
                            block: blk.block_order,
                            text: blk.transcoded_text,
                            report,
                        });
                    }
                }
                out
            } else {
                let raw = fs::read_to_string(&input)
                    .with_context(|| format!("failed to read {}", input.display()))?;
                raw.lines()
                    .enumerate()
                    .filter(|(_, l)| !l.trim().is_empty())
                    .map(|(idx, line)| GrammarItem {
                        page: None,
                        block: idx + 1,
                        text: line.to_string(),
                        report: run_grammar_check(line, gmode, engine),
                    })
                    .collect()
            };

            let total_items = items.len();
            let flagged_items = items.iter().filter(|it| !it.report.clean).count();
            let total_errors: usize = items.iter().map(|it| it.report.error_count).sum();
            let total_amb: usize = items.iter().map(|it| it.report.ambiguous_count).sum();
            let total_var: usize = items.iter().map(|it| it.report.variant_count).sum();

            let filtered: Vec<&GrammarItem> = items
                .iter()
                .filter(|it| match filter {
                    GrammarFilterArg::All => true,
                    GrammarFilterArg::Flagged => !it.report.clean,
                    GrammarFilterArg::Clean => it.report.clean,
                    GrammarFilterArg::Errors => it.report.error_count > 0,
                })
                .collect();

            match format {
                GrammarFormatArg::Json => {
                    println!("{}", serde_json::to_string_pretty(&filtered)?);
                }
                GrammarFormatArg::Text => {
                    println!(
                        "Grammar Check [{}]: items={total_items} flagged={flagged_items} clean={} | errors={total_errors} ambiguous={total_amb} variants={total_var}",
                        gmode.as_str(),
                        total_items.saturating_sub(flagged_items),
                    );
                    for it in &filtered {
                        let loc = match it.page {
                            Some(p) => format!("p.{p}#{}", it.block),
                            None => format!("L{}", it.block),
                        };
                        let status = if it.report.clean {
                            "CLEAN"
                        } else if it.report.error_count > 0 {
                            "ERROR"
                        } else if it.report.ambiguous_count > 0 {
                            "AMBIGUOUS"
                        } else {
                            "VARIANT"
                        };
                        println!("  [{status}] {loc}: {}", it.text);
                        for iss in &it.report.issues {
                            let sug = iss
                                .suggestion
                                .as_deref()
                                .map(|s| format!(" -> {s}"))
                                .unwrap_or_default();
                            println!(
                                "    - ({}/{}) {}{}: {}",
                                iss.severity.as_str(),
                                iss.category,
                                iss.token,
                                sug,
                                iss.message
                            );
                        }
                    }
                }
            }

            if fail_on_error && total_errors > 0 {
                bail!("grammar check found {total_errors} error-severity defect(s)");
            }
        }
    }

    Ok(())
}

fn parse_page_spec(spec: &str) -> Result<Vec<usize>> {
    let mut pages = Vec::new();
    for part in spec.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((a, b)) = trimmed.split_once('-') {
            let start: usize = a.trim().parse().context("invalid start page in range")?;
            let end: usize = b.trim().parse().context("invalid end page in range")?;
            if start == 0 || end < start {
                bail!("invalid page range: {trimmed}");
            }
            for p in start..=end {
                pages.push(p);
            }
        } else {
            let p: usize = trimmed.parse().context("invalid page number")?;
            if p == 0 {
                bail!("page numbers are 1-based");
            }
            pages.push(p);
        }
    }
    if pages.is_empty() {
        bail!("--pages must specify at least one 1-based page number");
    }
    Ok(pages)
}

fn fmt_opt_score(score: Option<f32>) -> String {
    match score {
        Some(v) => format!("{v:.3}"),
        None => "n/a".to_string(),
    }
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn render_visual_report_html(title: &str, report: &DocumentVisualReport) -> String {
    let esc_title = html_escape(title);
    let mut out = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <title>akshar Visual-Semantic Report — {esc_title}</title>\
         <style>\
         body{{font-family:system-ui,-apple-system,sans-serif;margin:24px;background:#f8fafc;color:#0f172a}}\
         h1{{margin:0 0 8px}} .summary{{display:flex;gap:12px;flex-wrap:wrap;margin:12px 0 20px}}\
         .pill{{background:#fff;border:1px solid #cbd5e1;border-radius:999px;padding:4px 12px;font-weight:600;font-size:13px}}\
         .card{{background:#fff;border:1px solid #e2e8f0;border-radius:10px;padding:12px 14px;margin-bottom:12px}}\
         .pass{{border-left:4px solid #047857}} .warn{{border-left:4px solid #b45309}} .fail{{border-left:4px solid #b91c1c}}\
         .meta{{font-size:12px;color:#475569;margin-bottom:6px;font-family:ui-monospace,monospace}}\
         .txt{{font-size:16px;margin-bottom:8px;line-height:1.6}}\
         img{{max-width:100%;height:auto;border:1px solid #e2e8f0;border-radius:6px;background:#fff}}\
         .legend{{font-size:12px;color:#475569;margin-bottom:16px}}\
         </style></head><body>\
         <h1>akshar Visual-Semantic Verification</h1>\
         <div class=\"legend\">Each strip shows: <strong>Top</strong> = Original PDF crop · <strong>Middle</strong> = Re-rendered parsed Unicode · <strong>Bottom</strong> = Diff overlay (charcoal = match, <span style=\"color:#b91c1c\">red = only in PDF</span>, <span style=\"color:#1d4ed8\">blue = only in parsed</span>)</div>\
         <div class=\"summary\">\
         <span class=\"pill\">File: {esc_title}</span>\
         <span class=\"pill\">Status: {}</span>\
         <span class=\"pill\">Pages: {}/{}</span>\
         <span class=\"pill\">Blocks: {} (Pass {}, Warn {}, Fail {})</span>\
         <span class=\"pill\">Mean Score: {}</span>\
         <span class=\"pill\">Min Score: {}</span>\
         </div>",
        report.status.as_str(),
        report.evaluated_pages,
        report.page_count,
        report.evaluated_blocks,
        report.passed_blocks,
        report.warned_blocks,
        report.failed_blocks,
        fmt_opt_score(report.mean_visual_score),
        fmt_opt_score(report.min_visual_score),
    );

    for p in &report.pages {
        out.push_str(&format!(
            "<h2>Page {} ({} · {}) — mean {}, fail {}</h2>",
            p.page_number,
            html_escape(&p.extraction_mode),
            p.status.as_str(),
            fmt_opt_score(p.mean_visual_score),
            p.failed_blocks
        ));
        for b in &p.blocks {
            if b.verdict == VisualVerdict::Skipped {
                continue;
            }
            let cls = match b.verdict {
                VisualVerdict::Pass => "pass",
                VisualVerdict::Warn => "warn",
                VisualVerdict::Fail => "fail",
                VisualVerdict::Skipped => "",
            };
            out.push_str(&format!(
                "<div class=\"card {cls}\">\
                 <div class=\"meta\">#{order} [{verdict:?}] score={score:.3} · shape={shape:.2} · zone={zone:.2} · word_gaps={gap:.2} (orig={ow}, parsed={pw}) · aspect={asp:.2} · font={font} · flags={flags}</div>\
                 <div class=\"txt\">{txt}</div>",
                order = b.block_order,
                verdict = b.verdict,
                score = b.visual_score,
                shape = b.glyph_shape_score,
                zone = b.zone_profile_score,
                gap = b.word_gap_score,
                ow = b.orig_word_segments,
                pw = b.parsed_word_segments,
                asp = b.aspect_score,
                font = html_escape(&b.font_name),
                flags = html_escape(&b.flags.join(", ")),
                txt = html_escape(&b.parsed_text),
            ));
            if let Some(ref png) = b.diff_strip_png {
                let b64 = base64_encode(png);
                out.push_str(&format!(
                    "<img alt=\"Visual diff strip\" src=\"data:image/png;base64,{b64}\" />"
                ));
            }
            out.push_str("</div>");
        }
    }
    out.push_str("</body></html>");
    out
}

fn run_grammar_check(text: &str, mode: GrammarMode, engine: GrammarEngineArg) -> GrammarReport {
    #[cfg_attr(not(feature = "varnavinyas"), allow(unused_mut))]
    let mut report = match engine {
        GrammarEngineArg::Orthotactics | GrammarEngineArg::Both => {
            check_nepali_grammar(text, mode)
        }
        GrammarEngineArg::Varnavinyas => GrammarReport::empty(mode),
    };

    #[cfg(feature = "varnavinyas")]
    if matches!(
        engine,
        GrammarEngineArg::Varnavinyas | GrammarEngineArg::Both
    ) {
        use akshar_transcode::{GrammarIssue, GrammarSeverity};
        use varnavinyas_parikshak::{
            CheckOptions, DiagnosticKind, OrthographyMode, PunctuationMode, check_text_with_options,
        };

        let opts = match mode {
            GrammarMode::Strict => CheckOptions {
                grammar: false,
                orthography_mode: OrthographyMode::AcademyStrict,
                punctuation_mode: PunctuationMode::Strict,
                include_noop_heuristics: false,
            },
            _ => CheckOptions {
                grammar: false,
                orthography_mode: OrthographyMode::CommonEditorial,
                punctuation_mode: PunctuationMode::NormalizedEditorial,
                include_noop_heuristics: false,
            },
        };
        for d in check_text_with_options(text, opts) {
            let severity = match d.kind {
                DiagnosticKind::Error => GrammarSeverity::Error,
                DiagnosticKind::Ambiguous => GrammarSeverity::Ambiguous,
                DiagnosticKind::Variant => GrammarSeverity::Variant,
            };
            let suggestion = (!d.correction.is_empty() && d.correction != d.incorrect)
                .then_some(d.correction);
            report.issues.push(GrammarIssue {
                span: d.span,
                token: d.incorrect,
                suggestion,
                category: d.category.as_code().to_string(),
                severity,
                source: "varnavinyas".to_string(),
                message: d.explanation,
            });
        }
        report.error_count = report
            .issues
            .iter()
            .filter(|i| i.severity == GrammarSeverity::Error)
            .count();
        report.ambiguous_count = report
            .issues
            .iter()
            .filter(|i| i.severity == GrammarSeverity::Ambiguous)
            .count();
        report.variant_count = report
            .issues
            .iter()
            .filter(|i| i.severity == GrammarSeverity::Variant)
            .count();
        report.issue_count = report.issues.len();
        report.clean = report.issue_count == 0;
    }

    report
}

fn write_text_output(path: Option<&std::path::Path>, content: &str) -> Result<()> {
    match path {
        Some(p) => {
            fs::write(p, content)?;
            println!("Wrote output to {}", p.display());
        }
        None => print!("{content}"),
    }
    Ok(())
}
