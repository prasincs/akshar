use anyhow::{Context, Result, bail};
use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    let Some(cmd) = args.next() else {
        print_usage();
        return Ok(());
    };

    match cmd.as_str() {
        "build-release" => build_release(),
        "build-web" => build_web(false),
        "build-web-release" => build_web(true),
        "build-static" => {
            let mut public_url: Option<String> = None;
            while let Some(arg) = args.next() {
                if arg == "--public-url" {
                    let val = args
                        .next()
                        .context("missing value after `--public-url`")?;
                    public_url = Some(val);
                } else if let Some(val) = arg.strip_prefix("--public-url=") {
                    public_url = Some(val.to_string());
                } else {
                    bail!("unknown argument for `build-static`: {arg}");
                }
            }
            build_static(public_url.as_deref())
        }
        _ => {
            print_usage();
            bail!("unknown xtask command: {cmd}");
        }
    }
}

fn print_usage() {
    eprintln!("Usage: cargo xtask <command>");
    eprintln!("Commands:");
    eprintln!("  build-release                 Build akshar-web (trunk --release) then akshar-cli (--release)");
    eprintln!("  build-web                     Build akshar-web via trunk (dev)");
    eprintln!("  build-web-release             Build akshar-web via trunk (--release)");
    eprintln!("  build-static [--public-url U] Build 100% static Wasm bundle into target/static-dist");
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask sits inside workspace root")
        .to_path_buf()
}

fn normalize_public_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "/" {
        return "/".to_string();
    }
    let with_leading = if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    };
    if with_leading.ends_with('/') {
        with_leading
    } else {
        format!("{with_leading}/")
    }
}

fn build_static(public_url: Option<&str>) -> Result<()> {
    let root = workspace_root();
    let effective_public_url = normalize_public_url(public_url.unwrap_or("/"));

    let mut cmd = Command::new("trunk");
    cmd.current_dir(&root).args([
        "build",
        "--release",
        "--config",
        "Trunk.static.toml",
        "--features",
        "static-wasm",
        "--public-url",
        &effective_public_url,
    ]);
    let status = cmd
        .status()
        .context("failed to execute `trunk build` for static-wasm — is `trunk` installed in PATH?")?;
    if !status.success() {
        bail!("`trunk build` (static-wasm) failed with status {status}");
    }

    let dist_dir = root.join("target/static-dist");
    let escaped_base = effective_public_url.replace('\\', "\\\\").replace('"', "\\\"");
    let spa_404 = format!(
        r#"<!DOCTYPE html>
<html lang="ne">
<head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1.0" />
    <title>Redirecting — akshar</title>
    <script>
        (function () {{
            var base = "{escaped_base}";
            var fullPath = window.location.pathname + window.location.search + window.location.hash;
            try {{
                sessionStorage.setItem("akshar_spa_redirect", fullPath);
            }} catch (e) {{}}
            window.location.replace(base);
        }})();
    </script>
</head>
<body></body>
</html>
"#
    );
    fs::write(dist_dir.join("404.html"), spa_404)
        .context("failed to write target/static-dist/404.html")?;
    fs::write(dist_dir.join(".nojekyll"), "")
        .context("failed to write target/static-dist/.nojekyll")?;

    println!(
        "Built 100% static Wasm bundle (public_url={}): {}",
        effective_public_url,
        dist_dir.display()
    );
    Ok(())
}

fn build_web(release: bool) -> Result<()> {
    let root = workspace_root();
    let mut cmd = Command::new("trunk");
    cmd.current_dir(&root).arg("build");
    if release {
        cmd.arg("--release");
    }
    let status = cmd
        .status()
        .context("failed to execute `trunk build` — is `trunk` installed in PATH?")?;
    if !status.success() {
        bail!("`trunk build` failed with status {status}");
    }
    Ok(())
}

fn build_release() -> Result<()> {
    build_web(true)?;
    let root = workspace_root();
    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let status = Command::new(cargo)
        .current_dir(&root)
        .args(["build", "--release", "-p", "akshar-cli"])
        .status()
        .context("failed to execute `cargo build --release -p akshar-cli`")?;
    if !status.success() {
        bail!("`cargo build --release -p akshar-cli` failed with status {status}");
    }
    println!(
        "Built standalone release binary: {}",
        root.join("target/release/akshar").display()
    );
    Ok(())
}
