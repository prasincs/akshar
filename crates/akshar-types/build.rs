use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn git_output(workspace_root: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .current_dir(workspace_root)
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

fn sanitize_branch(raw: &str) -> String {
    raw.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' })
        .collect()
}

fn non_empty_env(name: &str) -> Option<String> {
    println!("cargo:rerun-if-env-changed={name}");
    env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn extract_short_version(full_version: &str, fallback_pkg_version: &str) -> String {
    let semver = full_version.split('+').next().unwrap_or(fallback_pkg_version);
    let semver = semver.trim_start_matches('v');
    if semver.is_empty() {
        format!("v{fallback_pkg_version}")
    } else {
        format!("v{semver}")
    }
}

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".into()));
    let workspace_root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .unwrap_or(&manifest_dir)
        .to_path_buf();

    // Watch git HEAD, current branch ref, and packed-refs so commits/switches refresh build info.
    if let Some(head_path) = git_output(&workspace_root, &["rev-parse", "--git-path", "HEAD"]) {
        emit_rerun_if_exists(&workspace_root, &head_path);
    }
    if let Some(sym_ref) = git_output(&workspace_root, &["symbolic-ref", "-q", "HEAD"])
        && let Some(ref_path) = git_output(&workspace_root, &["rev-parse", "--git-path", &sym_ref])
    {
        emit_rerun_if_exists(&workspace_root, &ref_path);
    }
    if let Some(packed_refs) = git_output(&workspace_root, &["rev-parse", "--git-path", "packed-refs"])
    {
        emit_rerun_if_exists(&workspace_root, &packed_refs);
    }

    let pkg_version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_string());
    let profile = env::var("PROFILE").unwrap_or_else(|_| "unknown".to_string());
    let target = env::var("TARGET").unwrap_or_else(|_| "unknown".to_string());

    let override_version = non_empty_env("AKSHAR_BUILD_VERSION");
    let override_sha = non_empty_env("AKSHAR_GIT_SHA");
    let github_head_ref = non_empty_env("GITHUB_HEAD_REF");
    let github_ref_name = non_empty_env("GITHUB_REF_NAME");
    let github_event_name = non_empty_env("GITHUB_EVENT_NAME");

    let dirty = override_sha.is_none() && git_is_dirty(&workspace_root);
    let raw_sha = override_sha
        .or_else(|| git_output(&workspace_root, &["rev-parse", "--short=7", "HEAD"]));
    let git_sha = match raw_sha {
        Some(sha) if dirty && !sha.ends_with("-dirty") => format!("{sha}-dirty"),
        Some(sha) => sha,
        None => "unknown".to_string(),
    };

    let raw_branch = github_head_ref
        .or(github_ref_name)
        .or_else(|| git_output(&workspace_root, &["symbolic-ref", "--short", "HEAD"]));
    let branch_meta = raw_branch
        .as_deref()
        .map(|b| format!("{}-", sanitize_branch(b)))
        .unwrap_or_default();

    let is_shallow = git_output(&workspace_root, &["rev-parse", "--is-shallow-repository"])
        .is_some_and(|s| s == "true");

    let computed_version = if let Some(v) = override_version {
        v
    } else if !is_shallow
        && let Some(height_str) = git_output(&workspace_root, &["rev-list", "--count", "HEAD"])
        && let Ok(height) = height_str.parse::<u64>()
    {
        let is_default_branch = matches!(raw_branch.as_deref(), Some("main" | "master"))
            && github_event_name.as_deref() != Some("pull_request");
        let (minor, patch) = if is_default_branch {
            (height, 0)
        } else {
            let base_ref = ["origin/main", "origin/master"]
                .into_iter()
                .find(|r| git_output(&workspace_root, &["rev-parse", "--verify", r]).is_some());
            if let Some(base) = base_ref
                && let Some(mb) = git_output(&workspace_root, &["merge-base", base, "HEAD"])
                && let Some(mb_height_str) =
                    git_output(&workspace_root, &["rev-list", "--count", &mb])
                && let Ok(mb_height) = mb_height_str.parse::<u64>()
            {
                (mb_height, height.saturating_sub(mb_height))
            } else {
                (height, 0)
            }
        };
        format!("0.{minor}.{patch}+{branch_meta}{git_sha}")
    } else if git_sha != "unknown" {
        format!("{pkg_version}+{git_sha}")
    } else {
        pkg_version.clone()
    };

    let short_version = extract_short_version(&computed_version, &pkg_version);
    let display = if git_sha != "unknown" {
        format!("{short_version} ({git_sha})")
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
