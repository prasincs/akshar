use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn git_output(cwd: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .current_dir(cwd)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(args)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn git_is_dirty(workspace_root: &Path) -> bool {
    let Some(out) = Command::new("git")
        .current_dir(workspace_root)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(["status", "--porcelain", "--untracked-files=no"])
        .output()
        .ok()
    else {
        return false;
    };
    out.status.success() && !out.stdout.is_empty()
}

fn emit_rerun_if_exists(base: &Path, raw: &str) {
    let path = PathBuf::from(raw);
    let resolved = if path.is_absolute() {
        path
    } else {
        base.join(path)
    };
    if resolved.exists() {
        println!("cargo:rerun-if-changed={}", resolved.display());
    }
}

fn emit_rerun_if_git_path(workspace_root: &Path, git_rel: &str) {
    if let Some(p) = git_output(workspace_root, &["rev-parse", "--git-path", git_rel]) {
        emit_rerun_if_exists(workspace_root, &p);
    }
}

fn sanitize_single_line(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

fn sanitize_branch(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

fn sanitize_build_token(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

fn non_empty_env(name: &str) -> Option<String> {
    println!("cargo:rerun-if-env-changed={name}");
    env::var(name)
        .ok()
        .map(|v| sanitize_single_line(&v))
        .filter(|v| !v.is_empty())
}

fn extract_short_version(full_version: &str, fallback_pkg_version: &str) -> String {
    let semver = full_version
        .split('+')
        .next()
        .unwrap_or(fallback_pkg_version);
    let semver = semver.trim_start_matches('v');
    if semver.is_empty() {
        format!("v{fallback_pkg_version}")
    } else {
        format!("v{semver}")
    }
}

/// Extract trailing clean hex SHA (or `<hex>-dirty`) from SemVer `+build` metadata, if present.
fn extract_sha_from_version(full_version: &str) -> Option<String> {
    let meta = full_version.split_once('+')?.1;
    let (base, is_dirty) = match meta.strip_suffix("-dirty") {
        Some(rest) => (rest, true),
        None => (meta, false),
    };
    let tail = base.rsplit('-').next()?;
    if (7..=64).contains(&tail.len()) && tail.bytes().all(|b| b.is_ascii_hexdigit()) {
        if is_dirty {
            Some(format!("{tail}-dirty"))
        } else {
            Some(tail.to_string())
        }
    } else {
        None
    }
}

fn short_display_sha(sha: &str) -> String {
    let (hex, dirty) = match sha.strip_suffix("-dirty") {
        Some(h) => (h, true),
        None => (sha, false),
    };
    if hex.len() > 7 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        let trunc = &hex[..7];
        if dirty {
            format!("{trunc}-dirty")
        } else {
            trunc.to_string()
        }
    } else {
        sha.to_string()
    }
}

fn resolve_upstream_remote(
    workspace_root: &Path,
    override_remote: Option<&str>,
    expected_repo: &str,
) -> String {
    if let Some(r) = override_remote
        && !r.starts_with('-')
    {
        return r.to_string();
    }
    if let Some(remotes) = git_output(workspace_root, &["remote", "-v"]) {
        for line in remotes.lines() {
            if line.contains("(fetch)")
                && line.contains(expected_repo)
                && let Some(name) = line.split_whitespace().next()
                && !name.is_empty()
                && !name.starts_with('-')
            {
                return name.to_string();
            }
        }
    }
    "origin".to_string()
}

fn discover_workspace_root(manifest_dir: &Path) -> Option<PathBuf> {
    let top = git_output(manifest_dir, &["rev-parse", "--show-toplevel"])?;
    let root = PathBuf::from(top);
    // Ensure we never escape a packaged tarball into an unrelated enclosing git repo.
    if root.join("crates/akshar-types/Cargo.toml").is_file() {
        Some(root)
    } else {
        None
    }
}

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".into()));
    let pkg_version =
        sanitize_single_line(&env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".into()));
    let profile = sanitize_single_line(&env::var("PROFILE").unwrap_or_else(|_| "unknown".into()));
    let target = sanitize_single_line(&env::var("TARGET").unwrap_or_else(|_| "unknown".into()));

    let override_version = non_empty_env("AKSHAR_BUILD_VERSION");
    let override_sha = non_empty_env("AKSHAR_GIT_SHA").map(|s| sanitize_build_token(&s));
    let override_remote = non_empty_env("AUTO_VERSION_REMOTE");
    let override_repo = non_empty_env("AUTO_VERSION_REPO");
    let github_repo = non_empty_env("GITHUB_REPOSITORY");
    let github_head_ref = non_empty_env("GITHUB_HEAD_REF");
    let github_ref_name = non_empty_env("GITHUB_REF_NAME");
    let github_event_name = non_empty_env("GITHUB_EVENT_NAME");

    let workspace_root = discover_workspace_root(&manifest_dir);
    let expected_repo = override_repo
        .as_deref()
        .or(github_repo.as_deref())
        .unwrap_or("prasincs/akshar");

    let mut base_ref_watched: Option<String> = None;
    let resolved_remote = workspace_root
        .as_deref()
        .map(|root| resolve_upstream_remote(root, override_remote.as_deref(), expected_repo));

    if let Some(root) = workspace_root.as_deref() {
        // Watch HEAD, reflog (catches packed->loose commits, amends, rebases, resets),
        // index (catches dirty<->clean transitions without lock contention), and packed-refs.
        emit_rerun_if_git_path(root, "HEAD");
        emit_rerun_if_git_path(root, "logs/HEAD");
        emit_rerun_if_git_path(root, "index");
        emit_rerun_if_git_path(root, "packed-refs");
        if let Some(sym_ref) = git_output(root, &["symbolic-ref", "-q", "HEAD"]) {
            emit_rerun_if_git_path(root, &sym_ref);
        }
        if let Some(remote) = resolved_remote.as_deref() {
            for candidate in [
                format!("refs/remotes/{remote}/main"),
                format!("refs/remotes/{remote}/master"),
                "refs/heads/main".to_string(),
                "refs/heads/master".to_string(),
            ] {
                if git_output(root, &["rev-parse", "--verify", &candidate]).is_some() {
                    emit_rerun_if_git_path(root, &candidate);
                    let log_rel = format!("logs/{candidate}");
                    emit_rerun_if_git_path(root, &log_rel);
                    if base_ref_watched.is_none() {
                        base_ref_watched = Some(candidate);
                    }
                }
            }
        }
    }

    let (git_sha, computed_version) = if let Some(v) = override_version {
        let sha = override_sha
            .or_else(|| extract_sha_from_version(&v))
            .unwrap_or_else(|| "unknown".to_string());
        (sha, v)
    } else if let Some(root) = workspace_root.as_deref() {
        let dirty = override_sha.is_none() && git_is_dirty(root);
        // Match scripts/auto-version.sh (--short=12) for BUILD_VERSION; truncate to 7 for BUILD_DISPLAY.
        let raw_sha = override_sha
            .or_else(|| git_output(root, &["rev-parse", "--short=12", "HEAD"]))
            .map(|s| sanitize_build_token(&s));
        let sha = match raw_sha {
            Some(s) if dirty && !s.ends_with("-dirty") => format!("{s}-dirty"),
            Some(s) => s,
            None => "unknown".to_string(),
        };

        let raw_branch = github_head_ref
            .or(github_ref_name)
            .or_else(|| git_output(root, &["symbolic-ref", "--short", "HEAD"]));
        let branch_meta = raw_branch
            .as_deref()
            .map(|b| format!("{}-", sanitize_branch(b)))
            .unwrap_or_default();

        let is_shallow = git_output(root, &["rev-parse", "--is-shallow-repository"])
            .is_some_and(|s| s == "true");

        let version = if !is_shallow
            && let Some(height_str) = git_output(root, &["rev-list", "--count", "HEAD"])
            && let Ok(height) = height_str.parse::<u64>()
        {
            let is_default_branch = matches!(raw_branch.as_deref(), Some("main" | "master"))
                && github_event_name.as_deref() != Some("pull_request");
            let (minor, patch) = if is_default_branch {
                (height, 0)
            } else if let Some(base) = base_ref_watched.as_deref()
                && let Some(mb) = git_output(root, &["merge-base", base, "HEAD"])
                && let Some(mb_height_str) = git_output(root, &["rev-list", "--count", &mb])
                && let Ok(mb_height) = mb_height_str.parse::<u64>()
            {
                (mb_height, height.saturating_sub(mb_height))
            } else {
                (height, 0)
            };
            format!("0.{minor}.{patch}+{branch_meta}{sha}")
        } else if sha != "unknown" {
            format!("{pkg_version}+{sha}")
        } else {
            pkg_version.clone()
        };
        (sha, version)
    } else {
        let sha = override_sha.unwrap_or_else(|| "unknown".to_string());
        let version = if sha != "unknown" {
            format!("{pkg_version}+{sha}")
        } else {
            pkg_version.clone()
        };
        (sha, version)
    };

    let short_version = extract_short_version(&computed_version, &pkg_version);
    let display_sha = short_display_sha(&git_sha);
    let display = if display_sha != "unknown" {
        format!("{short_version} ({display_sha})")
    } else {
        short_version.clone()
    };
    let long_version = format!("{computed_version} ({target}, {profile})");

    println!("cargo:rustc-env=AKSHAR_BUILD_VERSION={computed_version}");
    println!("cargo:rustc-env=AKSHAR_BUILD_SHORT_VERSION={short_version}");
    println!("cargo:rustc-env=AKSHAR_GIT_SHA={git_sha}");
    println!("cargo:rustc-env=AKSHAR_BUILD_DISPLAY={display}");
    println!("cargo:rustc-env=AKSHAR_BUILD_PROFILE={profile}");
    println!("cargo:rustc-env=AKSHAR_BUILD_TARGET={target}");
    println!("cargo:rustc-env=AKSHAR_BUILD_LONG_VERSION={long_version}");
}
