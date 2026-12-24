use akshar_types::CorpusManifest;
use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

/// RAII cleanup guard ensuring temporary `.part` corpus downloads are removed on error or abort.
struct PartFileGuard {
    path: PathBuf,
    armed: bool,
}

impl PartFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PartFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn write_verified_pdf_atomic(dest: &Path, bytes: &[u8], expected_sha: Option<&str>) -> Result<String> {
    if !bytes.starts_with(b"%PDF-") {
        bail!("downloaded payload does not start with %PDF- header");
    }
    let actual_sha = hex::encode(Sha256::digest(bytes));
    if let Some(expected) = expected_sha
        && actual_sha != expected
    {
        bail!("SHA-256 mismatch: expected {expected}, got {actual_sha}");
    }
    let part_path = dest.with_extension("pdf.part");
    let mut guard = PartFileGuard::new(part_path.clone());
    fs::write(&part_path, bytes)
        .with_context(|| format!("failed to write temporary file {}", part_path.display()))?;
    fs::rename(&part_path, dest)
        .with_context(|| format!("failed to move {} into {}", part_path.display(), dest.display()))?;
    guard.disarm();
    Ok(actual_sha)
}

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
                let actual_sha = write_verified_pdf_atomic(&dest, &bytes, entry.sha256.as_deref())
                    .with_context(|| format!("failed saving corpus entry {}", entry.id))?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_corpus_write_verifies_sha_and_cleans_part_file() {
        let dir = std::env::temp_dir().join(format!("akshar-corpus-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("sample.pdf");
        let part = dest.with_extension("pdf.part");

        let err = write_verified_pdf_atomic(&dest, b"%PDF-1.4\nhello", Some("deadbeef"));
        assert!(err.is_err());
        assert!(!dest.exists());
        assert!(!part.exists());

        let bytes = b"%PDF-1.4\nhello";
        let expected_sha = hex::encode(Sha256::digest(bytes));
        let got_sha = write_verified_pdf_atomic(&dest, bytes, Some(&expected_sha)).unwrap();
        assert_eq!(got_sha, expected_sha);
        assert!(dest.exists());
        assert!(!part.exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
