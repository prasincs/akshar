//! `akshar-eval` CLI for Track A evaluation, regression gating, and immutable ledger logging.

#![forbid(unsafe_code)]

use akshar_eval::{
    ExperimentVerdict, append_ledger_record, compare_text, evaluate_gate, read_record_json,
};
use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Debug, Parser)]
#[command(
    name = "akshar-eval",
    about = "Track A evaluation harness, regression gate, and immutable JSONL experiment ledger"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Compare expected vs. actual UTF-8 text files and report CER, WER, and 9-bucket Akshara errors.
    CompareText {
        #[arg(long)]
        expected: PathBuf,
        #[arg(long)]
        actual: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Evaluate a candidate ExperimentRecord JSON against an immutable baseline record.
    Gate {
        #[arg(long)]
        baseline: PathBuf,
        #[arg(long)]
        candidate: PathBuf,
        #[arg(long)]
        max_cer_delta: f32,
        #[arg(long)]
        max_latency_ratio: f32,
    },
    /// Validate and append one immutable JSONL line to an experiment ledger.
    AppendLedger {
        #[arg(long)]
        ledger: PathBuf,
        #[arg(long)]
        record: PathBuf,
    },
}

fn run(cli: Cli) -> Result<ExitCode> {
    match cli.command {
        Commands::CompareText {
            expected,
            actual,
            json,
        } => {
            let exp_text = fs::read_to_string(&expected)
                .with_context(|| format!("failed to read expected file '{}'", expected.display()))?;
            let act_text = fs::read_to_string(&actual)
                .with_context(|| format!("failed to read actual file '{}'", actual.display()))?;
            let report = compare_text(&exp_text, &act_text);
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                let tax = &report.similarity.error_taxonomy;
                println!("CER: {:.4}%  WER: {:.4}%", report.cer * 100.0, report.wer * 100.0);
                println!(
                    "Semantic Score: {:.4}  Spaceless Char Sim: {:.4}",
                    report.similarity.semantic_score, report.similarity.spaceless_char_similarity
                );
                println!(
                    "Flags: missing_space_suspected={} digit_script_mismatch={}",
                    report.similarity.missing_space_suspected,
                    report.similarity.digit_script_mismatch
                );
                println!("Akshara Errors (total={}):", tax.total_edits);
                for (kind, count) in tax.as_ordered_pairs() {
                    println!("  {:<20} {}", kind.as_str(), count);
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Gate {
            baseline,
            candidate,
            max_cer_delta,
            max_latency_ratio,
        } => {
            let base = read_record_json(&baseline)?;
            let cand = read_record_json(&candidate)?;
            let report = evaluate_gate(&base, &cand, max_cer_delta, max_latency_ratio)?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            if report.verdict == ExperimentVerdict::Reject {
                Ok(ExitCode::FAILURE)
            } else {
                Ok(ExitCode::SUCCESS)
            }
        }
        Commands::AppendLedger { ledger, record } => {
            let rec = read_record_json(&record)?;
            append_ledger_record(&ledger, &rec)?;
            println!(
                "appended experiment_id={} verdict={} ledger={}",
                rec.experiment_id,
                rec.verdict.as_str(),
                ledger.display()
            );
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}
