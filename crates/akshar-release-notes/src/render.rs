//! Render a collected `akshar` release as Markdown, Slack mrkdwn, or CHANGELOG.md entry.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::entries::{Area, Section};

#[derive(Debug, Clone, Serialize)]
pub struct Release {
    /// GitHub repository slug (`owner/name`).
    pub repo: String,
    /// Previous release tag or base ref (`None` for the initial release).
    pub from: Option<String>,
    /// Target release tag (e.g. `v0.42.0`).
    pub to: String,
    /// ISO commit date (`YYYY-MM-DD`) of the release commit.
    pub date: String,
    pub entries: Vec<Entry>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    /// PR number when this change came from a GitHub PR (`None` for direct commits on `main`).
    pub number: Option<u64>,
    /// Short commit SHA (always present, used when `number` is `None`).
    pub commit_sha: String,
    /// Link to the PR or commit on GitHub.
    pub url: String,
    /// Human-readable release note line.
    pub line: String,
    /// Primary human author login/name (empty if bot-authored).
    pub author: String,
    /// Human co-authors from `Co-authored-by:` trailers.
    pub co_authors: Vec<String>,
    /// One or more sections where this change appears.
    pub sections: Vec<Section>,
    pub breaking: bool,
    pub integrator_note: Option<String>,
}

impl Release {
    pub fn release_url(&self) -> String {
        format!("https://github.com/{}/releases/tag/{}", self.repo, self.to)
    }

    pub fn compare_url(&self) -> Option<String> {
        self.from
            .as_ref()
            .map(|from| format!("https://github.com/{}/compare/{}...{}", self.repo, from, self.to))
    }

    fn name(&self) -> &str {
        self.repo.rsplit('/').next().unwrap_or(&self.repo)
    }

    /// The release filtered to what `audience` should see.
    pub fn visible_to(&self, audience: Audience) -> Release {
        Release {
            entries: self
                .entries
                .iter()
                .filter(|e| audience.shows(e))
                .cloned()
                .collect(),
            ..self.clone()
        }
    }

    /// Unique human contributors in order of first appearance (bots already removed).
    pub fn contributors(&self, audience: Audience) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for e in self.entries.iter().filter(|e| audience.shows(e)) {
            for who in std::iter::once(&e.author).chain(&e.co_authors) {
                if !who.is_empty() && !out.contains(who) {
                    out.push(who.clone());
                }
            }
        }
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Audience {
    /// User-facing subsystem changes, Core, and Upgrade/Breaking notes.
    Public,
    /// Public plus Tooling/infra changes and co-author attribution.
    Internal,
}

impl Audience {
    fn shows(self, e: &Entry) -> bool {
        self == Audience::Internal || e.sections.iter().any(|s| *s != Section::Tooling)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Style {
    Markdown,
    Slack,
}

impl Style {
    fn bold(self, s: &str) -> String {
        match self {
            Style::Slack => format!("*{s}*"),
            Style::Markdown => format!("**{s}**"),
        }
    }

    fn heading(self, s: &str) -> String {
        match self {
            Style::Slack => format!("*{s}*"),
            Style::Markdown => format!("### {s}"),
        }
    }

    fn link(self, url: &str, text: &str) -> String {
        match self {
            Style::Slack => format!("<{url}|{text}>"),
            Style::Markdown => format!("[{text}]({url})"),
        }
    }

    /// Escape Slack control characters (`&`, `<`, `>`) so free text can't inject mentions/links.
    fn text(self, s: &str) -> String {
        match self {
            Style::Slack => s
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;"),
            Style::Markdown => s.to_string(),
        }
    }

    fn bullet(self) -> &'static str {
        match self {
            Style::Slack => "\u{2022} ",
            Style::Markdown => "- ",
        }
    }
}

fn section_sort_key(s: Section) -> (u8, &'static str) {
    match s {
        Section::Area(Area::Pdf) => (0, Area::Pdf.display_name()),
        Section::Area(Area::Transcode) => (1, Area::Transcode.display_name()),
        Section::Area(Area::Web) => (2, Area::Web.display_name()),
        Section::Area(Area::Cli) => (3, Area::Cli.display_name()),
        Section::Area(Area::Llm) => (4, Area::Llm.display_name()),
        Section::Core => (5, "Core"),
        Section::Tooling => (6, "Tooling & CI"),
    }
}

pub fn render(release: &Release, style: Style, audience: Audience, footer: Option<&str>) -> String {
    let mut out = String::new();
    let b = style.bullet();

    let header_links = match (&release.from, release.compare_url()) {
        (Some(from), Some(cmp)) => format!(
            "{}, {}",
            style.link(&release.release_url(), "release"),
            style.link(&cmp, &format!("diff from {from}"))
        ),
        _ => style.link(&release.release_url(), "release"),
    };

    out.push_str(&format!(
        "{} ({header_links})\n",
        style.bold(&format!("{} {}", release.name(), release.to)),
    ));

    let mut grouped: BTreeMap<(u8, &'static str), Vec<&Entry>> = BTreeMap::new();
    for e in release.entries.iter().filter(|e| audience.shows(e)) {
        for &s in &e.sections {
            if s == Section::Tooling && audience != Audience::Internal {
                continue;
            }
            grouped.entry(section_sort_key(s)).or_default().push(e);
        }
    }

    if grouped.is_empty() {
        out.push_str("\nNo user-facing changes in this release.\n");
    } else {
        for ((_, heading), entries) in &grouped {
            out.push_str(&format!("\n{}\n", style.heading(heading)));
            for e in entries {
                let breaking_prefix = if e.breaking { "**BREAKING:** " } else { "" };
                out.push_str(&format!(
                    "{b}{breaking_prefix}{} ({})\n",
                    style.text(&e.line),
                    credit(style, audience, e)
                ));
            }
        }
    }

    let notes: Vec<&Entry> = release
        .entries
        .iter()
        .filter(|e| audience.shows(e) && (e.breaking || e.integrator_note.is_some()))
        .collect();
    if !notes.is_empty() {
        out.push_str(&format!("\n{}\n", style.heading("Upgrade & Breaking Notes")));
        for e in notes {
            let text = style.text(e.integrator_note.as_deref().unwrap_or(&e.line));
            out.push_str(&format!("{b}{text} ({})\n", ref_link(style, e)));
        }
    }

    let thanks = release.contributors(audience);
    if !thanks.is_empty() {
        out.push_str(&format!(
            "\nThanks to everyone who contributed to this release: {}.\n",
            style.text(&thanks.join(", "))
        ));
    }

    if let Some(footer) = footer.map(str::trim).filter(|f| !f.is_empty()) {
        out.push_str(&format!("\n{footer}\n"));
    }
    out
}

/// Format a release section suitable for prepending to `CHANGELOG.md`.
pub fn format_changelog_section(release: &Release, audience: Audience) -> String {
    let body = render(release, Style::Markdown, audience, None);
    let body_without_header = body.split_once('\n').map_or(body.as_str(), |(_, rest)| rest);
    let compare = match (&release.from, release.compare_url()) {
        (Some(from), Some(cmp)) => format!(" ([diff from {from}]({cmp}))"),
        _ => String::new(),
    };
    format!(
        "## [{}]({}) — {}{compare}\n{body_without_header}",
        release.to,
        release.release_url(),
        release.date,
    )
}

/// Idempotently prepend a new release section into an existing `CHANGELOG.md`.
/// Returns `None` if `release.to` is already present in `existing`.
pub fn prepend_changelog(existing: &str, release: &Release, audience: Audience) -> Option<String> {
    let marker = format!("## [{}](", release.to);
    if existing.contains(&marker) {
        return None;
    }
    let section = format_changelog_section(release, audience);
    if existing.trim().is_empty() {
        return Some(format!(
            "# Changelog\n\nAll notable changes to `akshar` are documented in this file.\n\n{section}"
        ));
    }
    if let Some(pos) = existing.find("\n## ") {
        let (head, tail) = existing.split_at(pos + 1);
        Some(format!("{head}{section}\n{tail}"))
    } else {
        Some(format!("{}\n\n{section}", existing.trim_end()))
    }
}

fn ref_link(style: Style, e: &Entry) -> String {
    match e.number {
        Some(n) => style.link(&e.url, &format!("#{n}")),
        None => style.link(&e.url, &e.commit_sha),
    }
}

fn credit(style: Style, audience: Audience, e: &Entry) -> String {
    let mut parts = vec![ref_link(style, e)];
    if !e.author.is_empty() {
        parts.push(style.text(&e.author));
    }
    if audience == Audience::Internal && !e.co_authors.is_empty() {
        parts.push(format!(
            "co-author {}",
            style.text(&e.co_authors.join(", "))
        ));
    }
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_entry(n: Option<u64>, sha: &str, line: &str, author: &str, sections: Vec<Section>) -> Entry {
        let url = match n {
            Some(num) => format!("https://github.com/prasincs/akshar/pull/{num}"),
            None => format!("https://github.com/prasincs/akshar/commit/{sha}"),
        };
        Entry {
            number: n,
            commit_sha: sha.to_string(),
            url,
            line: line.to_string(),
            author: author.to_string(),
            co_authors: vec![],
            sections,
            breaking: false,
            integrator_note: None,
        }
    }

    fn sample_release() -> Release {
        let mut breaking = sample_entry(
            Some(25),
            "f6e1bb0",
            "Repair poisoned MS-Word Kalimati CMaps",
            "prasincs",
            vec![Section::Area(Area::Pdf)],
        );
        breaking.breaking = true;
        breaking.integrator_note = Some("Re-ingest PDFs with poisoned CMaps.".to_string());
        breaking.co_authors = vec!["alice".to_string()];

        Release {
            repo: "prasincs/akshar".to_string(),
            from: Some("v0.20.0".to_string()),
            to: "v0.42.0".to_string(),
            date: "2026-12-21".to_string(),
            entries: vec![
                breaking,
                sample_entry(
                    None,
                    "61346f8",
                    "Add GitHub repo link to Wasm UI",
                    "prasincs",
                    vec![Section::Area(Area::Web)],
                ),
                sample_entry(
                    Some(22),
                    "a630f47",
                    "Add Netlify PR previews",
                    "bob",
                    vec![Section::Tooling],
                ),
            ],
        }
    }

    #[test]
    fn public_markdown_hides_tooling_and_renders_exact_links() {
        let md = render(&sample_release(), Style::Markdown, Audience::Public, None);
        assert!(md.contains("**akshar v0.42.0**"));
        assert!(md.contains("### PDF Engine"));
        assert!(md.contains("[#25](https://github.com/prasincs/akshar/pull/25)"));
        assert!(md.contains("### Web & Wasm UI"));
        assert!(md.contains("[61346f8](https://github.com/prasincs/akshar/commit/61346f8)"));
        assert!(md.contains("### Upgrade & Breaking Notes"));
        assert!(!md.contains("Tooling & CI"));
        assert!(!md.contains("bob"));
    }

    #[test]
    fn internal_slack_escapes_control_chars_and_includes_tooling() {
        let mut r = sample_release();
        r.entries[1].line = "Handle `Vec<u8>` & <!channel>".to_string();
        let slack = render(&r, Style::Slack, Audience::Internal, Some("Notes footer\n"));
        assert!(slack.contains("*Tooling & CI*"));
        assert!(slack.contains("co-author alice"));
        assert!(slack.contains("Handle `Vec&lt;u8&gt;` &amp; &lt;!channel&gt;"));
        assert!(!slack.contains("<!channel>"));
        assert!(slack.ends_with("\nNotes footer\n"));
    }

    #[test]
    fn prepend_changelog_is_idempotent() {
        let r = sample_release();
        let first = prepend_changelog("", &r, Audience::Public).unwrap();
        assert!(first.contains("# Changelog"));
        assert!(first.contains("## [v0.42.0]("));
        assert!(prepend_changelog(&first, &r, Audience::Public).is_none());
    }
}
