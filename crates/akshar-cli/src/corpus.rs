use akshar_types::CorpusManifest;
use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;

pub async fn fetch_corpus(manifest_path: &Path, out_dir: &Path) -> Result<()> {
    let raw = fs::read_to_string(manifest_path)
        .with_context(|| format!("failed to read manifest {}", manifest_path.display()))?;
    let manifest: CorpusManifest =
        serde_json::from_str(&raw).context("invalid corpus_manifest.json")?;

    fs::create_dir_all(out_dir)
        .with_context(|| format!("failed to create output directory {}", out_dir.display()))?;

    let client = reqwest::Client::builder()
        .user_agent("akshar/0.1 (pure-rust nepali corpus fetcher)")
        .timeout(std::time::Duration::from_secs(30))
        .build()?;

    let mut fetched = 0usize;
    let mut skipped_or_failed = 0usize;

    for entry in &manifest.documents {
        let dest = out_dir.join(format!("{}.pdf", entry.id));
        if dest.exists() {
            let existing = fs::read(&dest)?;
            let actual_sha = hex::encode(Sha256::digest(&existing));
            if let Some(ref expected) = entry.sha256
                && &actual_sha != expected
            {
                bail!(
                    "SHA-256 mismatch for cached {}: expected {}, got {}",
                    entry.id,
                    expected,
                    actual_sha
                );
            }
            println!("[cached] {} ({}) sha256={}", entry.id, entry.domain_tag.as_str(), actual_sha);
            fetched += 1;
            continue;
        }

        println!("[fetch] {} -> {}", entry.id, entry.pdf_url);
        match client.get(&entry.pdf_url).send().await {
            Ok(resp) if resp.status().is_success() => {
                let bytes = resp.bytes().await?;
                if !bytes.starts_with(b"%PDF-") {
                    eprintln!(
                        "  [warn] {} did not return a PDF header (content may be HTML landing page); skipping",
                        entry.id
                    );
                    skipped_or_failed += 1;
                    continue;
                }
                let actual_sha = hex::encode(Sha256::digest(&bytes));
                if let Some(ref expected) = entry.sha256
                    && &actual_sha != expected
                {
                    bail!(
                        "SHA-256 mismatch for {}: expected {}, got {}",
                        entry.id,
                        expected,
                        actual_sha
                    );
                }
                fs::write(&dest, &bytes)?;
                println!("  [ok] saved {} ({} bytes, sha256={})", dest.display(), bytes.len(), actual_sha);
                fetched += 1;
            }
            Ok(resp) => {
                eprintln!("  [warn] {} returned HTTP {}; skipping", entry.id, resp.status());
                skipped_or_failed += 1;
            }
            Err(err) => {
                eprintln!("  [warn] failed to fetch {}: {err}", entry.id);
                skipped_or_failed += 1;
            }
        }
    }

    println!(
        "Corpus fetch finished: {} available in {}, {} skipped/unavailable.",
        fetched,
        out_dir.display(),
        skipped_or_failed
    );
    Ok(())
}
