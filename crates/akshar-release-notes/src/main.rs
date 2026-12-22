use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Parser;

use akshar_release_notes::render::{Audience, Style, prepend_changelog, render};
use akshar_release_notes::sources::{Git, collect, gh_repo};

/// Generate exact, categorized release notes for `akshar` from git history and merged PRs.
#[derive(Parser)]
#[command(name = "akshar-release-notes")]
struct Args {
    /// Target git tag or commit rev to announce. Defaults to the newest `v*` tag, or `HEAD` if none exist.
    #[arg(long)]
    to: Option<String>,

    /// Previous release tag or commit rev. Defaults to the `v*` tag before `--to` (or root commit if none).
    #[arg(long)]
    from: Option<String>,

    /// Explicit release tag label to display (useful before tagging `HEAD`, e.g. `--to HEAD --release-tag v0.45.0`).
    #[arg(long)]
    release_tag: Option<String>,

    /// GitHub repo as `owner/name`. Defaults to `gh repo view` or `origin` remote URL.
    #[arg(long)]
    repo: Option<String>,

    /// Checkout to read git history from.
    #[arg(long, default_value = ".")]
    repo_dir: PathBuf,

    #[arg(long, value_enum, default_value = "markdown")]
    format: Format,

    /// `public` hides tooling/infra and co-authors; `internal` includes everything.
    #[arg(long, value_enum, default_value = "public")]
    audience: Audience,

    /// Optional text file appended verbatim (e.g. deployment or SHA-256 notes).
    #[arg(long)]
    footer_file: Option<PathBuf>,

    /// Skip GitHub CLI (`gh`) queries and generate notes strictly from local git commits.
    #[arg(long, default_value_t = false)]
    no_gh: bool,

    /// Prepend the rendered release section idempotently into a CHANGELOG.md file instead of stdout.
    #[arg(long, value_name = "CHANGELOG_PATH")]
    write_changelog: Option<PathBuf>,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum Format {
    Markdown,
    Slack,
    /// Structured JSON data for downstream scripts.
    Json,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let git = Git {
        dir: &args.repo_dir,
    };

    let to_rev = match args.to {
        Some(t) => t,
        None => git
            .latest_tag_opt("HEAD")
            .unwrap_or_else(|| "HEAD".to_string()),
    };
    let release_tag = args.release_tag.unwrap_or_else(|| to_rev.clone());
    let from = match args.from {
        Some(f) => Some(f),
        None => git.latest_tag_opt(&format!("{to_rev}^")),
    };

    let use_gh = !args.no_gh;
    let repo = match args.repo {
        Some(r) => r,
        None => {
            if use_gh {
                gh_repo(&args.repo_dir)
                    .or_else(|_| {
                        git.infer_repo_from_origin()
                            .context("could not infer GitHub repo; pass --repo owner/name")
                    })?
            } else {
                git.infer_repo_from_origin()
                    .context("could not infer GitHub repo from origin; pass --repo owner/name")?
            }
        }
    };

    let footer = args
        .footer_file
        .map(|p| fs::read_to_string(&p).with_context(|| format!("read {}", p.display())))
        .transpose()?;

    let release = collect(
        &git,
        &repo,
        from.as_deref(),
        &to_rev,
        &release_tag,
        use_gh,
    )?;

    if let Some(changelog_path) = &args.write_changelog {
        let existing = if changelog_path.exists() {
            fs::read_to_string(changelog_path)
                .with_context(|| format!("read {}", changelog_path.display()))?
        } else {
            String::new()
        };
        if let Some(updated) = prepend_changelog(&existing, &release, args.audience) {
            fs::write(changelog_path, updated)
                .with_context(|| format!("write {}", changelog_path.display()))?;
            println!("Updated {}", changelog_path.display());
        } else {
            eprintln!(
                "{} already contains {}; nothing written.",
                changelog_path.display(),
                release.to
            );
        }
        return Ok(());
    }

    let out = match args.format {
        Format::Json => serde_json::to_string_pretty(&release.visible_to(args.audience))? + "\n",
        Format::Markdown => render(&release, Style::Markdown, args.audience, footer.as_deref()),
        Format::Slack => render(&release, Style::Slack, args.audience, footer.as_deref()),
    };
    print!("{out}");
    Ok(())
}
