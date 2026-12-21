//! Read the release range from local git and (optionally) PR metadata from GitHub via `gh`.
//!
//! Handles squash merges (`(#123)`), GitHub merge commits (`Merge pull request #123 ...`),
//! direct commits on `main`, and first-ever releases before any `v*` tag exists.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::entries::{
    CoAuthor, co_author_trailers, display_line, integrator_note, is_bot, is_breaking,
    pr_number_from_subject, sections_for,
};
use crate::render::{Entry, Release};

pub struct Git<'a> {
    pub dir: &'a Path,
}

#[derive(Debug, Clone)]
pub struct CommitInfo {
    pub sha: String,
    pub subject: String,
    pub author_name: String,
    pub author_email: String,
}

impl Git<'_> {
    pub fn run(&self, args: &[&str]) -> Result<String> {
        run(
            Command::new("git").arg("-C").arg(self.dir).args(args),
            "git",
            args,
        )
    }

    /// The newest release tag (`v[0-9]*`) at or before `rev`, or `None` if no release tag exists yet.
    pub fn latest_tag_opt(&self, rev: &str) -> Option<String> {
        self.run(&[
            "describe",
            "--tags",
            "--match",
            "v[0-9]*",
            "--abbrev=0",
            rev,
        ])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    }

    /// The committer date of `rev` as `YYYY-MM-DD`, so release dates are deterministic.
    pub fn date(&self, rev: &str) -> Result<String> {
        Ok(self
            .run(&["log", "-1", "--format=%cs", rev])?
            .trim()
            .to_string())
    }

    /// Verify `rev` resolves to a commit SHA.
    pub fn commit_sha(&self, rev: &str) -> Result<String> {
        Ok(self
            .run(&[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{rev}^{{commit}}"),
            ])
            .with_context(|| format!("{rev} is not a valid commit or tag"))?
            .trim()
            .to_string())
    }

    /// First-parent commits in `from..to` (or full first-parent history up to `to` when `from` is `None`),
    /// oldest first.
    pub fn commits(&self, from: Option<&str>, to: &str) -> Result<Vec<CommitInfo>> {
        let range = match from {
            Some(f) => format!("{f}..{to}"),
            None => to.to_string(),
        };
        let out = self.run(&[
            "log",
            "--first-parent",
            "--reverse",
            "--format=%H%x1f%s%x1f%an%x1f%ae",
            &range,
        ])?;
        Ok(out
            .lines()
            .filter_map(|line| {
                let mut parts = line.split('\x1f');
                let sha = parts.next()?.to_string();
                let subject = parts.next()?.to_string();
                let author_name = parts.next().unwrap_or_default().to_string();
                let author_email = parts.next().unwrap_or_default().to_string();
                Some(CommitInfo {
                    sha,
                    subject,
                    author_name,
                    author_email,
                })
            })
            .collect())
    }

    /// Files changed by a first-parent commit (handles squash, merge, and root commits).
    pub fn files(&self, sha: &str) -> Result<Vec<String>> {
        let has_parent = self
            .run(&["rev-parse", "--verify", "--quiet", &format!("{sha}^")])
            .is_ok();
        let out = if has_parent {
            self.run(&["diff", "--name-only", &format!("{sha}^"), sha])?
        } else {
            self.run(&["diff-tree", "--no-commit-id", "--name-only", "-r", "--root", sha])?
        };
        Ok(out.lines().map(str::to_string).collect())
    }

    pub fn message(&self, sha: &str) -> Result<String> {
        self.run(&["log", "-1", "--format=%B", sha])
    }

    /// Best-effort `owner/name` inferred from `origin` remote URL when `gh` isn't used.
    pub fn infer_repo_from_origin(&self) -> Option<String> {
        let url = self.run(&["remote", "get-url", "origin"]).ok()?;
        parse_github_slug(url.trim())
    }
}

fn parse_github_slug(url: &str) -> Option<String> {
    let trimmed = url.trim_end_matches(".git");
    if let Some(rest) = trimmed.strip_prefix("git@github.com:") {
        return (!rest.is_empty()).then(|| rest.to_string());
    }
    if let Some((_, rest)) = trimmed.split_once("github.com/") {
        return (!rest.is_empty()).then(|| rest.to_string());
    }
    None
}

#[derive(Debug, Deserialize)]
pub struct PullRequest {
    pub title: String,
    pub url: String,
    pub body: String,
    pub author: Author,
    pub labels: Vec<Label>,
}

#[derive(Debug, Deserialize)]
pub struct Author {
    pub login: String,
    #[serde(default)]
    pub is_bot: bool,
}

#[derive(Debug, Deserialize)]
pub struct Label {
    pub name: String,
}

pub fn gh_repo(dir: &Path) -> Result<String> {
    let args = [
        "repo",
        "view",
        "--json",
        "nameWithOwner",
        "--jq",
        ".nameWithOwner",
    ];
    Ok(
        run(Command::new("gh").current_dir(dir).args(args), "gh", &args)?
            .trim()
            .to_string(),
    )
}

pub fn gh_pr(repo: &str, number: u64) -> Result<PullRequest> {
    let n = number.to_string();
    let args = [
        "pr",
        "view",
        &n,
        "--repo",
        repo,
        "--json",
        "title,url,body,author,labels",
    ];
    let out = run(Command::new("gh").args(args), "gh", &args)?;
    serde_json::from_str(&out).with_context(|| format!("parse gh output for PR #{number}"))
}

/// Extract a clean title from a GitHub merge commit message (`Merge pull request #N from ...`
/// followed by a blank line and the PR title on the next non-empty line).
fn fallback_title_for_commit(subject: &str, message: &str) -> String {
    if subject.starts_with("Merge pull request #")
        && let Some(pr_title) = message
            .lines()
            .skip(1)
            .map(str::trim)
            .find(|l| !l.is_empty())
    {
        return pr_title.to_string();
    }
    subject.to_string()
}

/// Collect all release entries between `from` (optional) and `to_rev`.
/// When `use_gh` is true, PR commits enrich their title, body, labels, and author via `gh pr view`.
pub fn collect(
    git: &Git<'_>,
    repo: &str,
    from: Option<&str>,
    to_rev: &str,
    release_tag: &str,
    use_gh: bool,
) -> Result<Release> {
    git.commit_sha(to_rev)?;
    if let Some(f) = from {
        git.commit_sha(f)?;
    }

    let mut logins = Logins::default();
    let mut entries = Vec::new();

    for c in git.commits(from, to_rev)? {
        let short_sha = c.sha.chars().take(7).collect::<String>();
        let files = git.files(&c.sha)?;
        let message = git.message(&c.sha)?;
        let pr_num = pr_number_from_subject(&c.subject);

        let (title, body, labels, url, author) = if let (Some(num), true) = (pr_num, use_gh) {
            match gh_pr(repo, num) {
                Ok(pr) => {
                    let labels: Vec<String> = pr.labels.into_iter().map(|l| l.name).collect();
                    let author = if pr.author.is_bot || is_bot(&pr.author.login, "") {
                        String::new()
                    } else {
                        pr.author.login
                    };
                    (pr.title, pr.body, labels, pr.url, author)
                }
                Err(err) => {
                    eprintln!("warning: gh pr view #{num} failed ({err}); falling back to git commit");
                    let title = fallback_title_for_commit(&c.subject, &message);
                    let url = format!("https://github.com/{repo}/pull/{num}");
                    let author = resolve_commit_author(&c, repo, use_gh, &mut logins);
                    (title, message.clone(), Vec::new(), url, author)
                }
            }
        } else {
            let title = fallback_title_for_commit(&c.subject, &message);
            let url = match pr_num {
                Some(num) => format!("https://github.com/{repo}/pull/{num}"),
                None => format!("https://github.com/{repo}/commit/{}", c.sha),
            };
            let author = resolve_commit_author(&c, repo, use_gh, &mut logins);
            (title, message.clone(), Vec::new(), url, author)
        };

        let mut co_authors: Vec<String> = Vec::new();
        for co in co_author_trailers(&message) {
            let who = if use_gh {
                logins.resolve(repo, &co)
            } else {
                co.noreply_login().unwrap_or(co.name)
            };
            if !is_bot(&who, "") && who != author && !co_authors.contains(&who) {
                co_authors.push(who);
            }
        }

        entries.push(Entry {
            number: pr_num,
            commit_sha: short_sha,
            url,
            line: display_line(&title, &body),
            author,
            co_authors,
            sections: sections_for(&title, &files),
            breaking: is_breaking(&title, &labels, &body),
            integrator_note: integrator_note(&body),
        });
    }

    Ok(Release {
        repo: repo.to_string(),
        from: from.map(str::to_string),
        to: release_tag.to_string(),
        date: git.date(to_rev)?,
        entries,
    })
}

fn resolve_commit_author(
    c: &CommitInfo,
    repo: &str,
    use_gh: bool,
    logins: &mut Logins,
) -> String {
    if is_bot(&c.author_name, &c.author_email) {
        return String::new();
    }
    let co = CoAuthor {
        name: c.author_name.clone(),
        email: c.author_email.clone(),
    };
    let resolved = if use_gh {
        logins.resolve(repo, &co)
    } else {
        co.noreply_login().unwrap_or(co.name)
    };
    if is_bot(&resolved, "") {
        String::new()
    } else {
        resolved
    }
}

/// Co-author email -> GitHub login, cached per email.
#[derive(Default)]
struct Logins {
    cache: BTreeMap<String, Option<String>>,
}

impl Logins {
    fn resolve(&mut self, repo: &str, c: &CoAuthor) -> String {
        if let Some(login) = c.noreply_login() {
            return login;
        }
        if c.email.is_empty() {
            return c.name.clone();
        }
        let key = c.email.to_ascii_lowercase();
        let login = self
            .cache
            .entry(key)
            .or_insert_with(|| gh_login_for_email(repo, &c.email))
            .clone();
        login.unwrap_or_else(|| c.name.clone())
    }
}

fn gh_login_for_email(repo: &str, email: &str) -> Option<String> {
    let email: String = email
        .chars()
        .map(|c| match c {
            '+' => "%2B".to_string(),
            '&' => "%26".to_string(),
            '#' => "%23".to_string(),
            c => c.to_string(),
        })
        .collect();
    let path = format!("repos/{repo}/commits?author={email}&per_page=1");
    let args = ["api", &path, "--jq", ".[0].author.login // empty"];
    let login = run(Command::new("gh").args(args), "gh", &args).ok()?;
    let login = login.trim();
    (!login.is_empty()).then(|| login.to_string())
}

fn run(cmd: &mut Command, program: &str, args: &[&str]) -> Result<String> {
    let out = cmd
        .output()
        .with_context(|| format!("failed to run {program} (is it installed and on PATH?)"))?;
    if !out.status.success() {
        bail!(
            "{program} {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    String::from_utf8(out.stdout).with_context(|| format!("{program} output is not UTF-8"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entries::{Area, Section};
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempRepo(PathBuf);

    impl TempRepo {
        fn new(name: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "akshar-release-notes-{name}-{}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).unwrap();
            let repo = Self(dir);
            repo.git(&["init", "-q"]);
            repo
        }

        fn git(&self, args: &[&str]) -> String {
            let out = Command::new("git")
                .arg("-C")
                .arg(&self.0)
                .args([
                    "-c",
                    "user.name=Test Author",
                    "-c",
                    "user.email=123+testauthor@users.noreply.github.com",
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "tag.gpgsign=false",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
            String::from_utf8(out.stdout).unwrap()
        }

        fn write_and_commit(&self, path: &str, content: &str, msg: &str) {
            let full = self.0.join(path);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(full, content).unwrap();
            self.git(&["add", "-A"]);
            self.git(&["commit", "-q", "-m", msg]);
        }
    }

    impl Drop for TempRepo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn collects_initial_and_incremental_releases_offline_with_git_only() {
        let repo = TempRepo::new("collect");
        repo.write_and_commit(
            "crates/akshar-pdf/src/lib.rs",
            "// v1",
            "feat(pdf): initial PDF span extractor",
        );
        repo.git(&["tag", "v0.1.0"]);
        repo.write_and_commit(
            "crates/akshar-web/src/main.rs",
            "// v2",
            "Merge pull request #14 from prasincs/feat/ui\n\nfeat(web): add font provenance badges",
        );
        repo.write_and_commit(
            ".github/workflows/ci.yml",
            "# ci",
            "ci: add release workflow (#15)",
        );
        repo.git(&["tag", "v0.3.0"]);

        let git = Git { dir: &repo.0 };
        assert_eq!(git.latest_tag_opt("HEAD").as_deref(), Some("v0.3.0"));
        assert_eq!(git.latest_tag_opt("v0.3.0^").as_deref(), Some("v0.1.0"));

        // Incremental v0.1.0..v0.3.0
        let rel = collect(&git, "prasincs/akshar", Some("v0.1.0"), "v0.3.0", "v0.3.0", false)
            .unwrap();
        assert_eq!(rel.entries.len(), 2);
        assert_eq!(rel.entries[0].number, Some(14));
        assert_eq!(rel.entries[0].line, "Add font provenance badges");
        assert_eq!(rel.entries[0].sections, vec![Section::Area(Area::Web)]);
        assert_eq!(rel.entries[0].author, "testauthor");
        assert_eq!(rel.entries[1].number, Some(15));
        assert_eq!(rel.entries[1].sections, vec![Section::Tooling]);

        // Initial release (from = None) includes root commit too
        let initial =
            collect(&git, "prasincs/akshar", None, "v0.1.0", "v0.1.0", false).unwrap();
        assert_eq!(initial.entries.len(), 1);
        assert_eq!(initial.entries[0].line, "Initial PDF span extractor");
        assert_eq!(initial.entries[0].sections, vec![Section::Area(Area::Pdf)]);
    }

    #[test]
    fn parses_github_remote_slugs() {
        assert_eq!(
            parse_github_slug("git@github.com:prasincs/akshar.git").as_deref(),
            Some("prasincs/akshar")
        );
        assert_eq!(
            parse_github_slug("https://github.com/prasincs/akshar.git").as_deref(),
            Some("prasincs/akshar")
        );
    }
}
