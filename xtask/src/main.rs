use anyhow::{Context, Result, bail};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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
        "bench" => {
            let mut json_path: Option<PathBuf> = None;
            let mut include_wasm = false;
            while let Some(arg) = args.next() {
                if arg == "--json" {
                    let val = args.next().context("missing value after `--json`")?;
                    json_path = Some(PathBuf::from(val));
                } else if let Some(val) = arg.strip_prefix("--json=") {
                    json_path = Some(PathBuf::from(val));
                } else if arg == "--include-wasm" {
                    include_wasm = true;
                } else {
                    bail!("unknown argument for `bench`: {arg}");
                }
            }
            run_bench(json_path.as_deref(), include_wasm)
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
    eprintln!("  bench [--json P] [--include-wasm] Run pure-Rust release benchmarks (and optional Wasm size)");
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

fn rustflags_with_wasm_simd() -> String {
    match env::var("RUSTFLAGS") {
        Ok(existing) if !existing.trim().is_empty() => {
            if existing.contains("target-feature=+simd128") || existing.contains("+simd128") {
                existing
            } else {
                format!("{existing} -C target-feature=+simd128")
            }
        }
        _ => "-C target-feature=+simd128".to_string(),
    }
}

fn build_static(public_url: Option<&str>) -> Result<()> {
    let root = workspace_root();
    let effective_public_url = normalize_public_url(public_url.unwrap_or("/"));

    let mut cmd = Command::new("trunk");
    cmd.current_dir(&root)
        .env("RUSTFLAGS", rustflags_with_wasm_simd())
        .args([
            "build",
            "--release",
            "--cargo-profile",
            "wasm-release",
            "--config",
            "Trunk.static.toml",
            "--features",
            "static-wasm,image-preprocess",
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
            window.location.replace(base + (window.location.hash || ""));
        }})();
    </script>
</head>
<body>
    <noscript><p style="font:15px/1.5 system-ui,sans-serif;max-width:34rem;margin:2rem auto;padding:1rem;">JavaScript is disabled. Open <a href="{escaped_base}verify.html">verify.html</a> to verify a QR stamp without WebAssembly.</p></noscript>
</body>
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
        cmd.env("RUSTFLAGS", rustflags_with_wasm_simd())
            .args(["--release", "--cargo-profile", "wasm-release"]);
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

fn build_static_to_stderr(public_url: &str) -> Result<()> {
    let root = workspace_root();
    let effective_public_url = normalize_public_url(public_url);

    let output = Command::new("trunk")
        .current_dir(&root)
        .args([
            "build",
            "--release",
            "--config",
            "Trunk.static.toml",
            "--features",
            "static-wasm",
            "--public-url",
            &effective_public_url,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .output()
        .context("failed to execute `trunk build` for static-wasm — is `trunk` installed in PATH?")?;
    if !output.stdout.is_empty() {
        eprint!("{}", String::from_utf8_lossy(&output.stdout));
    }
    if !output.status.success() {
        bail!("`trunk build` (static-wasm) failed with status {}", output.status);
    }
    eprintln!(
        "Built 100% static Wasm bundle (public_url={}): {}",
        effective_public_url,
        root.join("target/static-dist").display()
    );
    Ok(())
}

fn run_bench(json_path: Option<&Path>, include_wasm: bool) -> Result<()> {
    let root = workspace_root();
    if include_wasm {
        build_static_to_stderr("/akshar/")?;
    }

    let resolved_json = match json_path {
        Some(p) if p.is_absolute() => Some(p.to_path_buf()),
        Some(p) => Some(
            env::current_dir()
                .context("failed to read current working directory")?
                .join(p),
        ),
        None => None,
    };

    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let mut cmd = Command::new(cargo);
    cmd.current_dir(&root)
        .args(["run", "--release", "--package", "akshar-bench", "--"]);
    if let Some(path) = &resolved_json {
        cmd.arg("--json").arg(path);
    }
    if include_wasm {
        cmd.arg("--require-wasm");
    }

    let status = cmd
        .status()
        .context("failed to execute `cargo run --release --package akshar-bench`")?;
    if !status.success() {
        bail!("`akshar-bench` failed with status {status}");
    }
    Ok(())
}
