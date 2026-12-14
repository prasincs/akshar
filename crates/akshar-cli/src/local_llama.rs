use akshar_types::{DownloadLocalModelRequest, LocalLlamaStatus, LocalModelInfo, StartLocalLlamaRequest};
use anyhow::{Context, Result, bail};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;

struct RunningServer {
    child: Child,
    port: u16,
    model_filename: String,
    mmproj_filename: Option<String>,
}

/// Manages local GGUF model files in `<data-dir>/models/` and an optional local `llama.cpp`
/// (`llama-server`) child process serving OpenAI-compatible `/v1/chat/completions` & `/v1/models`.
pub struct LocalLlamaManager {
    models_dir: PathBuf,
    running: Mutex<Option<RunningServer>>,
}

impl Drop for LocalLlamaManager {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.running.lock()
            && let Some(mut srv) = guard.take()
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
            running: Mutex::new(None),
        })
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

    pub fn status(&self) -> Result<LocalLlamaStatus> {
        let bin = Self::find_llama_server();
        let models = self.list_models()?;
        let mut guard = self.running.lock().unwrap();
        // Clean up exited process if it crashed/stopped
        if let Some(srv) = guard.as_mut()
            && let Ok(Some(_)) = srv.child.try_wait()
        {
            *guard = None;
        }
        let (running, base_url, active_model, active_mmproj) = match guard.as_ref() {
            Some(srv) => (
                true,
                Some(format!("http://127.0.0.1:{}/v1", srv.port)),
                Some(srv.model_filename.clone()),
                srv.mmproj_filename.clone(),
            ),
            None => (false, None, None, None),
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

    /// Download a `.gguf` model (or `--mmproj` vision projector) from a URL (e.g. Hugging Face)
    /// into `<data-dir>/models/` using streaming I/O.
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
        // Prevent path traversal
        let safe_name: String = derived_name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
            .collect();
        if safe_name.is_empty() || !safe_name.to_ascii_lowercase().ends_with(".gguf") {
            bail!("Filename must end with .gguf (got `{safe_name}`)");
        }

        let dest = self.models_dir.join(&safe_name);
        let tmp_dest = self.models_dir.join(format!("{safe_name}.part"));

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
        Ok(LocalModelInfo {
            is_mmproj: safe_name.to_ascii_lowercase().contains("mmproj"),
            filename: safe_name,
            path: dest.to_string_lossy().to_string(),
            size_bytes: total,
        })
    }

    /// Start local `llama-server` serving the chosen GGUF (+ optional mmproj for Vision VLMs)
    /// and wait until `/health` responds OK.
    pub async fn start_server(&self, req: &StartLocalLlamaRequest) -> Result<LocalLlamaStatus> {
        let bin = Self::find_llama_server().ok_or_else(|| {
            anyhow::anyhow!(
                "`llama-server` binary not found in PATH or ~/.local/bin. Install llama.cpp first."
            )
        })?;
        let model_path = self.models_dir.join(req.model_filename.trim());
        if !model_path.is_file() {
            bail!("GGUF model not found: {}", model_path.display());
        }
        let mmproj_path = match req.mmproj_filename.as_deref().map(str::trim) {
            Some(m) if !m.is_empty() => {
                let p = self.models_dir.join(m);
                if !p.is_file() {
                    bail!("mmproj GGUF not found: {}", p.display());
                }
                Some((m.to_string(), p))
            }
            _ => None,
        };
        let port = req.port.unwrap_or(8091);

        // Stop any existing managed llama-server first
        self.stop_server()?;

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

        let child = cmd
            .spawn()
            .with_context(|| format!("failed to spawn {}", bin.display()))?;

        {
            let mut guard = self.running.lock().unwrap();
            *guard = Some(RunningServer {
                child,
                port,
                model_filename: req.model_filename.trim().to_string(),
                mmproj_filename: mmproj_path.map(|(n, _)| n),
            });
        }

        // Wait up to 30 seconds for llama-server /health to report ready
        let health_url = format!("http://127.0.0.1:{port}/health");
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(2))
            .build()?;
        for _ in 0..60 {
            if let Ok(resp) = client.get(&health_url).send().await
                && resp.status().is_success()
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }

        self.status()
    }

    pub fn stop_server(&self) -> Result<LocalLlamaStatus> {
        {
            let mut guard = self.running.lock().unwrap();
            if let Some(mut srv) = guard.take() {
                let _ = srv.child.kill();
                let _ = srv.child.wait();
            }
        }
        self.status()
    }
}
