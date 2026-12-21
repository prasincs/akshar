//! Turn one merged PR or direct commit into a categorized release-note entry:
//! which subsystem section(s) it belongs in, the exact display line, breaking/upgrade notes,
//! and who to credit.

use std::collections::BTreeSet;

use serde::Serialize;

/// User-facing `akshar` product subsystem areas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Area {
    Pdf,
    Transcode,
    Web,
    Cli,
    Llm,
}

impl Area {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Pdf => "PDF Engine",
            Self::Transcode => "Transcoder & Fonts",
            Self::Web => "Web & Wasm UI",
            Self::Cli => "CLI & Server",
            Self::Llm => "AI & Vision OCR",
        }
    }

    pub fn from_scope_token(token: &str) -> Option<Self> {
        match token.trim().to_ascii_lowercase().as_str() {
            "pdf" | "akshar-pdf" | "cmap" | "kalimati" | "hayro" | "krilla" => Some(Self::Pdf),
            "transcode" | "akshar-transcode" | "fonts" | "preeti" | "ime" | "fuzzy" | "simd" => {
                Some(Self::Transcode)
            }
            "web" | "ui" | "wasm" | "akshar-web" | "a11y" | "vim" | "workbench" | "dashboard" => {
                Some(Self::Web)
            }
            "cli" | "server" | "db" | "api" | "akshar-cli" => Some(Self::Cli),
            "llm" | "ocr" | "ai" | "akshar-llm" => Some(Self::Llm),
            _ => None,
        }
    }
}

/// Where an entry is listed in rendered release notes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(tag = "kind", content = "area", rename_all = "snake_case")]
pub enum Section {
    Area(Area),
    /// User-visible cross-cutting change (shared types, corpus, assets, or wide sweeps).
    Core,
    /// CI, benchmarks, tests, docs, hooks, release plumbing. Shown to internal audience only.
    Tooling,
}

/// A PR touching more areas than this is a cross-cutting sweep, listed under Core.
const MAX_AREAS_PER_ENTRY: usize = 3;

/// Conventional-commit types that never change user-facing runtime behavior, whatever they touch.
const TOOLING_TYPES: &[&str] = &["ci", "build", "test", "docs", "style"];
/// Types that are tooling unless they touch a user-facing crate.
const CHORE_TYPES: &[&str] = &["chore"];
/// Scopes that mark a PR as tooling whatever its type.
const TOOLING_SCOPES: &[&str] = &[
    "ci", "cla", "deps", "hooks", "license", "release", "bench", "xtask", "docs",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conventional<'a> {
    pub kind: &'a str,
    pub scope: Option<&'a str>,
    pub breaking: bool,
    pub subject: &'a str,
}

/// Parse `type(scope)!: subject` (including comma-separated multi-scopes like `fix(pdf,transcode): ...`).
pub fn parse_conventional(title: &str) -> Option<Conventional<'_>> {
    let (head, subject) = title.split_once(": ")?;
    let (head, breaking) = match head.strip_suffix('!') {
        Some(h) => (h, true),
        None => (head, false),
    };
    let (kind, scope) = match head.split_once('(') {
        Some((k, rest)) => (k, Some(rest.strip_suffix(')')?)),
        None => (head, None),
    };
    let valid_kind = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ','))
    };
    let valid_scope = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '/' | ',' | ' '))
    };
    if !valid_kind(kind) || scope.is_some_and(|s| !valid_scope(s)) {
        return None;
    }
    Some(Conventional {
        kind,
        scope,
        breaking,
        subject: subject.trim(),
    })
}

/// Extract a GitHub PR number from either:
/// - a squash-merge subject: `feat(pdf): repair CMap (#25)`
/// - a GitHub merge commit subject: `Merge pull request #25 from owner/branch`
pub fn pr_number_from_subject(subject: &str) -> Option<u64> {
    let trimmed = subject.trim();
    if let Some(rest) = trimmed.strip_prefix("Merge pull request #") {
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if !digits.is_empty() {
            return digits.parse().ok();
        }
    }
    let start = trimmed.rfind("(#")?;
    trimmed[start + 2..].strip_suffix(')')?.parse().ok()
}

/// Map changed runtime repository paths (excluding `tests/` and `benches/`) to `akshar` product areas.
pub fn areas_touched(files: &[String]) -> BTreeSet<Area> {
    files
        .iter()
        .filter(|f| !f.contains("/tests/") && !f.contains("/benches/"))
        .filter_map(|f| {
            if f.starts_with("crates/akshar-pdf/") {
                Some(Area::Pdf)
            } else if f.starts_with("crates/akshar-transcode/") {
                Some(Area::Transcode)
            } else if f.starts_with("crates/akshar-web/") {
                Some(Area::Web)
            } else if f.starts_with("crates/akshar-cli/") {
                Some(Area::Cli)
            } else if f.starts_with("crates/akshar-llm/") {
                Some(Area::Llm)
            } else {
                None
            }
        })
        .collect()
}

/// Returns true when every changed file is pure tooling/docs/CI/tests (no runtime crate files).
fn files_are_tooling_only(files: &[String]) -> bool {
    !files.is_empty()
        && files.iter().all(|f| {
            f.contains("/tests/")
                || f.contains("/benches/")
                || f.starts_with(".github/")
                || f.starts_with(".githooks/")
                || f.starts_with("scripts/")
                || f.starts_with("tests/")
                || f.starts_with("docs/")
                || f.starts_with("xtask/")
                || f.starts_with("crates/akshar-bench/")
                || f.starts_with("crates/akshar-release-notes/")
                || matches!(
                    f.as_str(),
                    "README.md"
                        | "AGENTS.md"
                        | "LICENSE.md"
                        | "LICENSE-APACHE"
                        | "LICENSE-MIT"
                        | "THIRD_PARTY_NOTICES.md"
                        | "CHANGELOG.md"
                        | "netlify.toml"
                        | ".gitignore"
                )
        })
}

/// Determine which section(s) a PR or commit belongs in.
pub fn sections_for(title: &str, files: &[String]) -> Vec<Section> {
    let conventional = parse_conventional(title);
    let scope_tokens: Vec<&str> = conventional
        .as_ref()
        .and_then(|c| c.scope)
        .map(|s| s.split(',').map(str::trim).filter(|t| !t.is_empty()).collect())
        .unwrap_or_default();

    let all_scopes_tooling = !scope_tokens.is_empty()
        && scope_tokens
            .iter()
            .all(|s| TOOLING_SCOPES.contains(&s.to_ascii_lowercase().as_str()));

    let explicit_tooling = conventional
        .as_ref()
        .is_some_and(|c| TOOLING_TYPES.contains(&c.kind) || all_scopes_tooling);
    if explicit_tooling {
        return vec![Section::Tooling];
    }

    let touched = areas_touched(files);
    if !touched.is_empty() && touched.len() <= MAX_AREAS_PER_ENTRY {
        return touched.into_iter().map(Section::Area).collect();
    }

    if touched.is_empty() {
        let scoped_areas: BTreeSet<Area> = scope_tokens
            .iter()
            .filter_map(|t| Area::from_scope_token(t))
            .collect();
        if !scoped_areas.is_empty() && scoped_areas.len() <= MAX_AREAS_PER_ENTRY {
            return scoped_areas.into_iter().map(Section::Area).collect();
        }
        if conventional
            .as_ref()
            .is_some_and(|c| CHORE_TYPES.contains(&c.kind))
            || files_are_tooling_only(files)
        {
            return vec![Section::Tooling];
        }
    }

    vec![Section::Core]
}

/// The line shown for a PR or commit: its `## Release note` section if present,
/// otherwise the title without the conventional commit prefix.
pub fn display_line(title: &str, body: &str) -> String {
    if let Some(note) = section_text(body, &["release note", "release notes"])
        && let Some(first) = note.split("\n\n").next()
    {
        return single_line(first);
    }
    let subject = parse_conventional(title).map_or(title, |c| c.subject);
    capitalize(subject.trim())
}

/// Text under a markdown heading named one of `names` (case-insensitive), up to the next
/// heading of any level. Empty sections count as absent.
pub fn section_text(body: &str, names: &[&str]) -> Option<String> {
    let mut lines = body.lines();
    for line in lines.by_ref() {
        let Some(heading) = heading_text(line) else {
            continue;
        };
        let heading = heading.trim_end_matches(':').to_ascii_lowercase();
        if names.contains(&heading.as_str()) {
            break;
        }
    }
    let text: Vec<&str> = lines.take_while(|l| heading_text(l).is_none()).collect();
    let text = text.join("\n").trim().to_string();
    (!text.is_empty()).then_some(text)
}

fn heading_text(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    let hashes = trimmed.chars().take_while(|c| *c == '#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    trimmed[hashes..].strip_prefix(' ').map(str::trim)
}

/// A breaking change: `!` in the title, a `breaking` label, or a `BREAKING CHANGE` trailer.
pub fn is_breaking(title: &str, labels: &[String], body: &str) -> bool {
    parse_conventional(title).is_some_and(|c| c.breaking)
        || labels.iter().any(|l| l.eq_ignore_ascii_case("breaking"))
        || body.contains("BREAKING CHANGE")
}

/// The upgrade/integrator note to highlight for a PR, if it has one.
pub fn integrator_note(body: &str) -> Option<String> {
    section_text(
        body,
        &[
            "integrator note",
            "integrator notes",
            "integration note",
            "upgrade note",
            "upgrade notes",
            "breaking change",
            "breaking changes",
        ],
    )
    .map(|t| single_line(&t))
}

/// Accounts that are not human contributors. `gh` reports GitHub Apps as `app/<name>`.
pub fn is_bot(login_or_name: &str, email: &str) -> bool {
    let l = login_or_name.to_ascii_lowercase();
    let e = email.to_ascii_lowercase();
    l.ends_with("[bot]")
        || l.starts_with("app/")
        || e.contains("[bot]")
        || l == "copilot"
        || l.starts_with("claude")
        || l.starts_with("github-actions")
        || l.starts_with("dependabot")
        || e == "noreply@anthropic.com"
        || e == "noreply@github.com"
}

/// A `Co-authored-by:` trailer. The email is only used to resolve a GitHub login and is
/// never rendered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoAuthor {
    pub name: String,
    pub email: String,
}

impl CoAuthor {
    /// The GitHub login when the email is a GitHub noreply address.
    pub fn noreply_login(&self) -> Option<String> {
        github_login(&self.email)
    }
}

/// Human co-authors from `Co-authored-by:` trailers, bots and duplicate emails removed.
pub fn co_author_trailers(message: &str) -> Vec<CoAuthor> {
    let mut out: Vec<CoAuthor> = Vec::new();
    for line in message.lines() {
        let Some(rest) = line.trim().strip_prefix("Co-authored-by:") else {
            continue;
        };
        let rest = rest.trim();
        let (name, email) = match rest.split_once('<') {
            Some((n, e)) => (n.trim(), e.trim_end_matches('>').trim()),
            None => (rest, ""),
        };
        let login_is_bot = github_login(email).is_some_and(|l| is_bot(&l, ""));
        if is_bot(name, email) || login_is_bot || name.is_empty() {
            continue;
        }
        if !out
            .iter()
            .any(|c| c.email.eq_ignore_ascii_case(email) && !email.is_empty())
        {
            out.push(CoAuthor {
                name: name.to_string(),
                email: email.to_string(),
            });
        }
    }
    out
}

fn github_login(email: &str) -> Option<String> {
    let local = email.strip_suffix("@users.noreply.github.com")?;
    let login = local.split_once('+').map_or(local, |(_, l)| l);
    (!login.is_empty()).then(|| login.to_string())
}

fn single_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn conventional_titles_single_and_multi_scope() {
        let c = parse_conventional("fix(pdf,transcode)!: repair poisoned CMap").unwrap();
        assert_eq!(
            (c.kind, c.scope, c.breaking, c.subject),
            ("fix", Some("pdf,transcode"), true, "repair poisoned CMap")
        );
        let c = parse_conventional("ci: add benchmark regression job").unwrap();
        assert_eq!((c.kind, c.scope), ("ci", None));
        assert!(parse_conventional("Add a thing: with colon").is_none());
        assert!(parse_conventional("no colon here").is_none());
    }

    #[test]
    fn pr_number_handles_both_squash_and_merge_commits() {
        assert_eq!(
            pr_number_from_subject("feat(pdf): add Kalimati repair (#8)"),
            Some(8)
        );
        assert_eq!(
            pr_number_from_subject("Merge pull request #25 from prasincs/fix/moljpa"),
            Some(25)
        );
        assert_eq!(pr_number_from_subject("Merge branch 'main'"), None);
        assert_eq!(pr_number_from_subject("see (#12) for context"), None);
    }

    #[test]
    fn sections_route_by_crate_files_scope_and_tooling_rules() {
        assert_eq!(
            sections_for(
                "fix(pdf,transcode): repair poisoned CMap",
                &files(&[
                    "crates/akshar-pdf/src/kalimati_cmap.rs",
                    "crates/akshar-transcode/src/lib.rs",
                ])
            ),
            vec![Section::Area(Area::Pdf), Section::Area(Area::Transcode)]
        );
        assert_eq!(
            sections_for(
                "ci(bench): add regression job",
                &files(&[".github/workflows/bench-regression.yml"])
            ),
            vec![Section::Tooling]
        );
        assert_eq!(
            sections_for(
                "chore(ci,license): add Netlify previews",
                &files(&["netlify.toml", "LICENSE-APACHE"])
            ),
            vec![Section::Tooling]
        );
        assert_eq!(
            sections_for(
                "test(pdf): add visual diff suite",
                &files(&["crates/akshar-pdf/tests/visual_semantic_verify.rs"])
            ),
            vec![Section::Tooling]
        );
        assert_eq!(
            sections_for(
                "feat: add shared provenance DTO",
                &files(&["crates/akshar-types/src/lib.rs"])
            ),
            vec![Section::Core]
        );
        // Test-only changes inside runtime crates route to Tooling
        assert_eq!(
            sections_for(
                "Standardize Python tooling on uv",
                &files(&[
                    "AGENTS.md",
                    "crates/akshar-pdf/tests/pymupdf_oracle.rs",
                    "crates/akshar-transcode/tests/python_oracle.rs",
                ])
            ),
            vec![Section::Tooling]
        );
        // Multi-type prefix like `docs,ui:` strips cleanly
        assert_eq!(
            display_line("docs,ui: highlight SIMD benchmarks", ""),
            "Highlight SIMD benchmarks"
        );
    }

    #[test]
    fn wide_sweeps_touching_more_than_three_areas_go_to_core() {
        let f = files(&[
            "crates/akshar-pdf/src/lib.rs",
            "crates/akshar-transcode/src/lib.rs",
            "crates/akshar-web/src/main.rs",
            "crates/akshar-cli/src/main.rs",
        ]);
        assert_eq!(
            sections_for("refactor: workspace edition 2024 sweep", &f),
            vec![Section::Core]
        );
    }

    #[test]
    fn release_note_section_overrides_title() {
        let body = "## Summary\nstuff\n\n## Release note\n\nRepairs MS-Word poisoned\nKalimati CMaps.\n\nMore detail.\n## Verification\n";
        assert_eq!(
            display_line("fix(pdf): repair CMap", body),
            "Repairs MS-Word poisoned Kalimati CMaps."
        );
        assert_eq!(
            display_line("fix(pdf): repair CMap", "## Summary\nx"),
            "Repair CMap"
        );
    }

    #[test]
    fn breaking_and_upgrade_notes_detected() {
        let body = "## Summary\nx\n### Upgrade notes:\nRe-run `cargo xtask build-static`.\n## Verification\ny";
        assert_eq!(
            integrator_note(body).as_deref(),
            Some("Re-run `cargo xtask build-static`.")
        );
        assert!(is_breaking("feat!: change JSON schema", &[], ""));
        assert!(is_breaking("fix: x", &["breaking".into()], ""));
        assert!(is_breaking("fix: x", &[], "BREAKING CHANGE: y"));
        assert!(!is_breaking("fix: x", &[], "clean"));
    }

    #[test]
    fn co_authors_strip_bots_and_duplicates() {
        let msg = "subject\n\nCo-authored-by: Claude <noreply@anthropic.com>\nCo-authored-by: Copilot <1+Copilot@users.noreply.github.com>\nCo-authored-by: Jane Doe <jane@example.com>\nCo-authored-by: Jane Doe <jane@example.com>\n";
        let got = co_author_trailers(msg);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].name, "Jane Doe");
    }
}
