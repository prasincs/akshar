use akshar_cli::assets::embedded_font_bytes;
use akshar_cli::corpus::fetch_corpus;
use akshar_cli::db::Database;
use akshar_cli::export_feedback::{FeedbackTarget, export_feedback};
use akshar_cli::server::{AppState, build_router};
use akshar_pdf::{
    ExportPdfBlock, ExportPdfMode, export_unicode_pdf, extract_document_from_bytes,
};
use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(
    name = "akshar",
    version,
    about = "100% Pure-Rust Nepali PDF-to-Unicode Workbench, Wasm UI, CLI & Crowd-RLHF Engine"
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
    /// Headless batch PDF-to-Unicode converter for pipelines and CI
    Convert {
        /// Input PDF file path
        input: PathBuf,
        /// Output file path (prints to stdout for text formats if omitted)
        #[arg(short = 'o', long = "output")]
        output: Option<PathBuf>,
        /// Output format: md, txt, json, pdf, bilingual-pdf
        #[arg(long, value_enum, default_value_t = ConvertFormat::Md)]
        format: ConvertFormat,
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
                "akshar listening on http://{addr} [{mode}] (data_dir={})",
                data_dir.display()
            );
            axum::serve(listener, app).await?;
        }
        Commands::Convert {
            input,
            output,
            format,
        } => {
            let pdf_bytes = fs::read(&input)
                .with_context(|| format!("failed to read {}", input.display()))?;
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
                    let bytes = export_unicode_pdf(title, &blocks, ExportPdfMode::Nepali, &fonts)?;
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
    }

    Ok(())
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
