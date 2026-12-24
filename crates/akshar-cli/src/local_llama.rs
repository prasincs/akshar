use akshar_types::{DownloadLocalModelRequest, LocalLlamaStatus, LocalModelInfo, StartLocalLlamaRequest};
use anyhow::{Context, Result, bail};
use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

struct RunningServer {
    child: Child,
    port: u16,
    model_filename: String,
    mmproj_filename: Option<String>,
}

/// Explicit lifecycle FSM for the managed local `llama-server` child process.
enum LlamaProcessState {
    Stopped,
    Starting,
    Running(RunningServer),
    Failed(#[allow(dead_code)] String),
}

impl LlamaProcessState {
    fn take_running(&mut self) -> Option<RunningServer> {
        match std::mem::replace(self, Self::Stopped) {
            Self::Running(srv) => Some(srv),
            other => {
                *self = other;
                None
            }
        }
    }
}

/// RAII guard that removes a staged `.part` download file unless disarmed after atomic rename.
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

/// Strictly validate a GGUF filename to a single normal path component ending in `.gguf`,
/// rejecting path traversal (`..`), absolute paths, separators (`/` or `\`), and special chars.
pub fn sanitize_gguf_filename(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("GGUF filename must not be empty");
    }
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains("..") {
        bail!("Invalid GGUF filename (path separators or `..` are not allowed): `{trimmed}`");
    }
    let path = Path::new(trimmed);
    let mut comps = path.components();
    let Some(Component::Normal(name)) = comps.next() else {
        bail!("Invalid GGUF filename: `{trimmed}`");
    };
    if comps.next().is_some() {
        bail!("Invalid GGUF filename (must be a single filename component): `{trimmed}`");
    }
    let name_str = name.to_string_lossy();
    if !name_str
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
    {
        bail!("Invalid characters in GGUF filename: `{name_str}`");
    }
    if !name_str.to_ascii_lowercase().ends_with(".gguf") {
        bail!("Filename must end with .gguf (got `{name_str}`)");
    }
    Ok(name_str.into_owned())
}

/// Manages local GGUF model files in `<data-dir>/models/` and an optional local `llama.cpp`
/// (`llama-server`) child process serving OpenAI-compatible `/v1/chat/completions` & `/v1/models`.
pub struct LocalLlamaManager {
    models_dir: PathBuf,
    state: tokio::sync::Mutex<LlamaProcessState>,
    download_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl Drop for LocalLlamaManager {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.state.try_lock()
            && let Some(mut srv) = guard.take_running()
        {
            let _ = srv.child.kill();
            let _ = srv.child.wait();
        }
    }
}

impl LocalLlamaManager {
    pub fn new(data_dir: &Path) -> Result<Self> {
        let models_dir = data_dir.join("models");
        fs::create_dir_all(&models_dir)?;
        Ok(Self {
            models_dir,
            state: tokio::sync::Mutex::new(LlamaProcessState::Stopped),
            download_locks: Mutex::new(HashMap::new()),
        })
    }

    fn download_lock_for(&self, filename: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut map = self.download_locks.lock().unwrap();
        map.entry(filename.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    pub fn find_llama_server() -> Option<PathBuf> {
        let mut candidates = Vec::new();
        if let Ok(explicit) = std::env::var("AKSHAR_LLAMA_SERVER_BIN")
            && !explicit.trim().is_empty()
        {
            candidates.push(PathBuf::from(explicit));
        }
        if let Ok(home) = std::env::var("HOME") {
            candidates.push(PathBuf::from(&home).join(".local/bin/llama-server"));
            candidates.push(PathBuf::from(&home).join(".local/llama-cpp/llama-server"));
        }
        candidates.push(PathBuf::from("/opt/homebrew/bin/llama-server"));
        candidates.push(PathBuf::from("/usr/local/bin/llama-server"));
        if let Ok(path_var) = std::env::var("PATH") {
            for dir in std::env::split_paths(&path_var) {
                candidates.push(dir.join("llama-server"));
            }
        }
        candidates.into_iter().find(|p| p.is_file())
    }

    pub fn list_models(&self) -> Result<Vec<LocalModelInfo>> {
        let mut models = Vec::new();
        if !self.models_dir.exists() {
            return Ok(models);
        }
        for entry in fs::read_dir(&self.models_dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_file()
                && path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("gguf"))
            {
                let filename = entry.file_name().to_string_lossy().to_string();
                let size_bytes = entry.metadata().map(|m| m.len()).unwrap_or(0);
                let is_mmproj = filename.to_ascii_lowercase().contains("mmproj");
                models.push(LocalModelInfo {
                    filename,
                    path: path.to_string_lossy().to_string(),
                    size_bytes,
                    is_mmproj,
                });
            }
        }
        models.sort_by(|a, b| a.filename.cmp(&b.filename));
        Ok(models)
    }

    fn status_from_state(&self, state: &mut LlamaProcessState) -> Result<LocalLlamaStatus> {
        let bin = Self::find_llama_server();
        let models = self.list_models()?;
        // Clean up exited process if it crashed/stopped
        if let LlamaProcessState::Running(srv) = state
            && let Ok(Some(exit)) = srv.child.try_wait()
        {
            *state = LlamaProcessState::Failed(format!("llama-server exited ({exit})"));
        }
        let (running, base_url, active_model, active_mmproj) = match state {
            LlamaProcessState::Running(srv) => (
                true,
                Some(format!("http://127.0.0.1:{}/v1", srv.port)),
                Some(srv.model_filename.clone()),
                srv.mmproj_filename.clone(),
            ),
            _ => (false, None, None, None),
        };
        Ok(LocalLlamaStatus {
            llama_server_found: bin.is_some(),
            llama_server_path: bin.map(|p| p.to_string_lossy().to_string()),
            running,
            base_url,
            active_model,
            active_mmproj,
            models,
        })
    }

    pub async fn status(&self) -> Result<LocalLlamaStatus> {
        let mut guard = self.state.lock().await;
        self.status_from_state(&mut guard)
    }

    /// Download a `.gguf` model (or `--mmproj` vision projector) from a URL (e.g. Hugging Face)
    /// into `<data-dir>/models/` using streaming I/O with per-filename serialization and RAII
    /// `.part` cleanup on error.
    pub async fn download_model(&self, req: &DownloadLocalModelRequest) -> Result<LocalModelInfo> {
        let url = req.url.trim();
        if !url.starts_with("https://") && !url.starts_with("http://") {
            bail!("Model download URL must start with https:// or http://");
        }
        let derived_name = req
            .filename
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| {
                url.split('?')
                    .next()
                    .unwrap_or(url)
                    .rsplit('/')
                    .next()
                    .unwrap_or("model.gguf")
                    .to_string()
            });
        let safe_name = if let Some(explicit) = req
            .filename
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            sanitize_gguf_filename(explicit)?
        } else {
            let filtered: String = derived_name
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
                .collect();
            sanitize_gguf_filename(&filtered)?
        };

        let file_lock = self.download_lock_for(&safe_name);
        let _dl_guard = file_lock.lock().await;

        let dest = self.models_dir.join(&safe_name);
        let tmp_dest = self
            .models_dir
            .join(format!("{safe_name}.{}.part", Uuid::new_v4()));
        let mut part_guard = PartFileGuard::new(tmp_dest.clone());

        let client = reqwest::Client::builder()
            .user_agent("akshar/0.1")
            .timeout(std::time::Duration::from_secs(600))
            .build()?;

        let mut resp = client
            .get(url)
            .send()
            .await
            .with_context(|| format!("failed to download model from {url}"))?;
        if !resp.status().is_success() {
            bail!("Download failed with HTTP {}", resp.status());
        }

        let mut file = tokio::fs::File::create(&tmp_dest).await?;
        let mut total: u64 = 0;
        while let Some(chunk) = resp.chunk().await? {
            tokio::io::AsyncWriteExt::write_all(&mut file, &chunk).await?;
            total += chunk.len() as u64;
        }
        tokio::io::AsyncWriteExt::flush(&mut file).await?;
        drop(file);

        fs::rename(&tmp_dest, &dest)?;
        part_guard.disarm();
        Ok(LocalModelInfo {
            is_mmproj: safe_name.to_ascii_lowercase().contains("mmproj"),
            filename: safe_name,
            path: dest.to_string_lossy().to_string(),
            size_bytes: total,
        })
    }

    /// Start local `llama-server` serving the chosen GGUF (+ optional mmproj for Vision VLMs)
    /// and wait until `/health` responds OK. Holds the process FSM mutex continuously across
    /// `stop -> spawn -> health_poll` to prevent orphan processes.
    pub async fn start_server(&self, req: &StartLocalLlamaRequest) -> Result<LocalLlamaStatus> {
        let model_filename = sanitize_gguf_filename(&req.model_filename)?;
        let mmproj_spec = match req.mmproj_filename.as_deref().map(str::trim) {
            Some(m) if !m.is_empty() => {
                let safe_mmproj = sanitize_gguf_filename(m)?;
                Some(safe_mmproj)
            }
            _ => None,
        };
        let bin = Self::find_llama_server().ok_or_else(|| {
            anyhow::anyhow!(
                "`llama-server` binary not found in PATH or ~/.local/bin. Install llama.cpp first."
            )
        })?;
        let model_path = self.models_dir.join(&model_filename);
        if !model_path.is_file() {
            bail!("GGUF model not found: {}", model_path.display());
        }
        let mmproj_path = match mmproj_spec {
            Some(m) => {
                let p = self.models_dir.join(&m);
                if !p.is_file() {
                    bail!("mmproj GGUF not found: {}", p.display());
                }
                Some((m, p))
            }
            None => None,
        };
        let port = req.port.unwrap_or(8091);

        let mut guard = self.state.lock().await;
        // Stop any existing managed llama-server atomically under the same lock
        if let Some(mut srv) = guard.take_running() {
            let _ = srv.child.kill();
            let _ = srv.child.wait();
        }
        *guard = LlamaProcessState::Starting;

        let mut cmd = Command::new(&bin);
        cmd.arg("--model")
            .arg(&model_path)
            .arg("--host")
            .arg("127.0.0.1")
            .arg("--port")
            .arg(port.to_string())
            .arg("--ctx-size")
            .arg("4096")
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some((_, ref mp)) = mmproj_path {
            cmd.arg("--mmproj").arg(mp);
        }

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                let msg = format!("failed to spawn {}: {e}", bin.display());
                *guard = LlamaProcessState::Failed(msg.clone());
                bail!("{msg}");
            }
        };

        // Wait up to 30 seconds for llama-server /health to report ready; bail immediately on
        // early exit and kill+reap the child if /health times out.
        let health_url = format!("http://127.0.0.1:{port}/health");
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(2))
            .build()?;
        let mut healthy = false;
        for _ in 0..60 {
            if let Ok(Some(exit)) = child.try_wait() {
                let msg = format!("llama-server exited before becoming healthy ({exit})");
                *guard = LlamaProcessState::Failed(msg.clone());
                bail!("{msg}");
            }
            if let Ok(resp) = client.get(&health_url).send().await
                && resp.status().is_success()
            {
                healthy = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        if !healthy {
            let _ = child.kill();
            let _ = child.wait();
            let msg = format!("llama-server did not pass /health on port {port} within 30s");
            *guard = LlamaProcessState::Failed(msg.clone());
            bail!("{msg}");
        }

        *guard = LlamaProcessState::Running(RunningServer {
            child,
            port,
            model_filename,
            mmproj_filename: mmproj_path.map(|(n, _)| n),
        });
        self.status_from_state(&mut guard)
    }

    /// Stop any managed `llama-server` and return `(status, stopped_base_url)`.
    pub async fn stop_server(&self) -> Result<(LocalLlamaStatus, Option<String>)> {
        let mut guard = self.state.lock().await;
        let stopped_url = if let Some(mut srv) = guard.take_running() {
            let _ = srv.child.kill();
            let _ = srv.child.wait();
            Some(format!("http://127.0.0.1:{}/v1", srv.port))
        } else {
            None
        };
        *guard = LlamaProcessState::Stopped;
        let status = self.status_from_state(&mut guard)?;
        Ok((status, stopped_url))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_gguf_filename_blocks_traversal_and_absolute_paths() {
        assert_eq!(sanitize_gguf_filename("model.gguf").unwrap(), "model.gguf");
        assert_eq!(
            sanitize_gguf_filename("qwen2.5-vl_q4_k_m.GGUF").unwrap(),
            "qwen2.5-vl_q4_k_m.GGUF"
        );
        for bad in [
            "",
            "../evil.gguf",
            "sub/model.gguf",
            "sub\\model.gguf",
            "/etc/passwd.gguf",
            "model.bin",
            "../../etc/shadow",
            "model name.gguf",
        ] {
            assert!(
                sanitize_gguf_filename(bad).is_err(),
                "expected rejection for {bad:?}"
            );
        }
    }

    #[test]
    fn part_file_guard_cleans_up_on_drop_unless_disarmed() {
        let dir = tempfile::tempdir().unwrap();
        let leaked = dir.path().join("failed.gguf.uuid.part");
        fs::write(&leaked, b"partial").unwrap();
        {
            let _guard = PartFileGuard::new(leaked.clone());
        }
        assert!(!leaked.exists(), ".part file must be removed on drop");

        let kept = dir.path().join("ok.gguf.uuid.part");
        fs::write(&kept, b"complete").unwrap();
        {
            let mut guard = PartFileGuard::new(kept.clone());
            guard.disarm();
        }
        assert!(kept.exists(), "disarmed guard must keep renamed file");
    }

    #[tokio::test]
    async fn start_server_rejects_traversal_before_spawning() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = LocalLlamaManager::new(dir.path()).unwrap();
        let err = mgr
            .start_server(&StartLocalLlamaRequest {
                model_filename: "../escape.gguf".to_string(),
                mmproj_filename: None,
                port: Some(18091),
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("path separators") || err.to_string().contains(".."));

        let err_mm = mgr
            .start_server(&StartLocalLlamaRequest {
                model_filename: "valid.gguf".to_string(),
                mmproj_filename: Some("/abs/mmproj.gguf".to_string()),
                port: Some(18091),
            })
            .await
            .unwrap_err();
        assert!(
            err_mm.to_string().contains("path separators") || err_mm.to_string().contains("..")
        );
    }
}
