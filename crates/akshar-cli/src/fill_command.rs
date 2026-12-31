//! Stateless local form filling. All output paths are new files.

use akshar_cli::assets::{embedded_extra_script_fonts, embedded_font_bytes};
use akshar_pdf::{FillRequest, fill_pdf_with_scripts, inspect_form_pages, render_page_png};
use anyhow::{Context, Result, bail};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

pub(super) fn run(
    input: &Path,
    answers: &Path,
    output: &Path,
    report: Option<&Path>,
    preview: Option<&Path>,
) -> Result<()> {
    let destinations = validate_destinations(input, answers, output, report, preview)?;
    let source = fs::read(input).context("failed to read the input PDF")?;
    let request: FillRequest =
        serde_json::from_slice(&fs::read(answers).context("failed to read the answers JSON")?)
            .context("invalid answers JSON; see docs/pdf-forms.md for the field schema")?;
    let filled = fill_pdf_with_scripts(
        &source,
        &request,
        &embedded_font_bytes()?,
        &embedded_extra_script_fonts()?,
    )
    .map_err(|error| {
        let code = error.code();
        anyhow::Error::new(error).context(code)
    })?;

    // Finish validation, rendering, and serialization before creating any output files.
    let report_bytes = report
        .map(|_| serde_json::to_vec_pretty(&filled.report))
        .transpose()?;
    let preview_bytes = preview
        .map(|_| {
            let pages = inspect_form_pages(&filled.pdf_bytes)?;
            let first = pages.first().context("filled PDF contains no pages")?;
            let dpi = preview_dpi_for_size(first.width_pt, first.height_pt)?;
            render_page_png(&filled.pdf_bytes, 1, dpi)
        })
        .transpose()
        .context("failed to render the first-page preview")?;
    let mut artifacts = vec![filled.pdf_bytes];
    if let Some(bytes) = report_bytes {
        artifacts.push(bytes);
    }
    if let Some(bytes) = preview_bytes {
        artifacts.push(bytes);
    }

    for (path, bytes) in destinations.iter().zip(artifacts) {
        write_new_file(path, &bytes)?;
    }
    println!("Wrote filled PDF to {}", output.display());
    Ok(())
}

fn preview_dpi_for_size(width_pt: f32, height_pt: f32) -> Result<f32> {
    let (width, height) = (f64::from(width_pt), f64::from(height_pt));
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        bail!("invalid dimensions for the first-page preview");
    }
    // The renderer clamps its scale to at least 0.5 (36 DPI). Check that lower
    // bound before invoking it so an unusually large page cannot allocate an
    // unbounded raster even when a tiny requested scale would appear safe.
    let minimum_pixels = (width * 0.5).ceil() * (height * 0.5).ceil();
    if minimum_pixels > 12_000_000.0 {
        bail!("first-page preview would exceed 12 million pixels at minimum DPI; omit --preview");
    }
    let scale = (2200.0 / width.max(height)).clamp(0.5, 2.0);
    Ok((scale * 72.0) as f32)
}

fn validate_destinations(
    input: &Path,
    answers: &Path,
    output: &Path,
    report: Option<&Path>,
    preview: Option<&Path>,
) -> Result<Vec<PathBuf>> {
    let inputs = [
        fs::canonicalize(input).context("input PDF does not exist")?,
        fs::canonicalize(answers).context("answers JSON does not exist")?,
    ];
    let paths = std::iter::once(output).chain(report).chain(preview);
    let mut seen = HashSet::new();
    let mut destinations = Vec::new();
    for path in paths {
        let Some(name) = path.file_name() else {
            bail!("output destination must name a file: {}", path.display());
        };
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let canonical_parent = fs::canonicalize(parent)
            .with_context(|| format!("output directory does not exist: {}", parent.display()))?;
        if !canonical_parent.is_dir() {
            bail!("output parent is not a directory: {}", parent.display());
        }
        let destination = canonical_parent.join(name);
        if inputs.contains(&destination) {
            bail!("output must not replace the input PDF or answers JSON");
        }
        if !seen.insert(destination.clone()) {
            bail!("PDF, report, and preview must use different output paths");
        }
        match fs::symlink_metadata(&destination) {
            Ok(_) => bail!("refusing to overwrite existing path: {}", path.display()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err).context("failed to inspect an output destination"),
        }
        destinations.push(destination);
    }
    Ok(destinations)
}

fn write_new_file(path: &Path, bytes: &[u8]) -> Result<()> {
    // create_new also rejects symlinks and files created after preflight.
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .with_context(|| format!("could not create new output file: {}", path.display()))?;
    file.write_all(bytes)
        .with_context(|| format!("could not finish output file: {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs(dir: &Path) -> (PathBuf, PathBuf) {
        let source = dir.join("synthetic-input.pdf");
        let answers = dir.join("synthetic-answers.json");
        fs::write(&source, b"synthetic source marker").unwrap();
        fs::write(&answers, br#"{"fields":[]}"#).unwrap();
        (source, answers)
    }

    #[test]
    fn rejects_input_or_answers_as_output_without_changing_them() {
        let dir = tempfile::tempdir().unwrap();
        let (source, answers) = inputs(dir.path());
        let output = dir.path().join("filled.pdf");
        assert!(validate_destinations(&source, &answers, &source, None, None).is_err());
        assert!(validate_destinations(&source, &answers, &output, Some(&answers), None).is_err());
        assert_eq!(fs::read(source).unwrap(), b"synthetic source marker");
        assert_eq!(fs::read(answers).unwrap(), br#"{"fields":[]}"#);
        assert!(!output.exists());
    }

    #[test]
    fn rejects_duplicate_output_aliases_and_existing_sidecars() {
        let dir = tempfile::tempdir().unwrap();
        let (source, answers) = inputs(dir.path());
        let output = dir.path().join("filled.pdf");
        let alias = dir.path().join(".").join("filled.pdf");
        assert!(validate_destinations(&source, &answers, &output, Some(&alias), None).is_err());
        let preview = dir.path().join("preview.png");
        fs::write(&preview, b"existing preview").unwrap();
        assert!(validate_destinations(&source, &answers, &output, None, Some(&preview)).is_err());
        assert_eq!(fs::read(preview).unwrap(), b"existing preview");
        assert!(!output.exists());
    }

    #[test]
    fn refuses_a_file_created_after_destination_validation() {
        let dir = tempfile::tempdir().unwrap();
        let (source, answers) = inputs(dir.path());
        let output = dir.path().join("filled.pdf");
        let destinations = validate_destinations(&source, &answers, &output, None, None).unwrap();
        fs::write(&output, b"created concurrently").unwrap();
        assert!(write_new_file(&destinations[0], b"replacement").is_err());
        assert_eq!(fs::read(output).unwrap(), b"created concurrently");
    }

    #[test]
    fn preview_keeps_normal_pages_sharp_and_reduces_large_pages() {
        assert_eq!(preview_dpi_for_size(612.0, 792.0).unwrap(), 144.0);
        let poster_dpi = preview_dpi_for_size(3000.0, 2400.0).unwrap();
        assert!((poster_dpi - 52.8).abs() < 0.01);
        assert!(f64::from(poster_dpi) / 72.0 * 3000.0 < 2201.0);
    }

    #[test]
    fn preview_rejects_unsafe_minimum_rasters_and_invalid_dimensions() {
        assert!(preview_dpi_for_size(10_000.0, 10_000.0).is_err());
        assert!(preview_dpi_for_size(f32::MAX, 10.0).is_err());
        assert!(preview_dpi_for_size(f32::NAN, 100.0).is_err());
        assert!(preview_dpi_for_size(100.0, 0.0).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_aliases_through_a_symlinked_directory() {
        let dir = tempfile::tempdir().unwrap();
        let (source, answers) = inputs(dir.path());
        let actual = dir.path().join("actual");
        fs::create_dir(&actual).unwrap();
        let alias = dir.path().join("alias");
        std::os::unix::fs::symlink(&actual, &alias).unwrap();
        assert!(
            validate_destinations(
                &source,
                &answers,
                &actual.join("filled.pdf"),
                Some(&alias.join("filled.pdf")),
                None,
            )
            .is_err()
        );
    }
}
