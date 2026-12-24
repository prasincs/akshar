use akshar_types::{ApiFormat, AvailableModelDto, SettingsDto};
use anyhow::{Context, Result, bail};
use async_openai::Client;
use async_openai::config::OpenAIConfig;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const VISION_SYSTEM_PROMPT: &str = "You are a verbatim Devanagari & English legal document transcriber for Nepali government gazettes, Supreme Court rulings, and land deeds. Transcribe every Devanagari word and inline English span EXACTLY as printed. NEVER modernize archaic legal spellings (e.g. preserve शर्तहरू, रजिष्ट्रेशन, कानून). NEVER alter or convert between Devanagari numerals (०-९) and Arabic numerals (0-9). Output ONLY the transcribed UTF-8 text with no commentary or markdown fences.";

const TYPO_CLEANUP_SYSTEM_PROMPT: &str = "You fix Devanagari OCR/scan typos in Nepali legal and regulatory documents (such as विकि -> बिक्री, कायालय -> कार्यालय). STRICT RULES: (1) Lock ALL digits (Devanagari ०-९ and Arabic 0-9), dates, currency amounts, land area units (रोपनी, आना, पैसा, दाम, Sq. M.), docket numbers, and proper nouns verbatim. (2) Do NOT paraphrase or modernize archaic legal vocabulary. (3) Return ONLY the cleaned text.";

const TRANSLATE_SYSTEM_PROMPT: &str = "You are a certified Nepali-to-English legal and regulatory translator. Produce a faithful, formal English translation of the provided Nepali clause. Preserve all statutory references, Bikram Sambat dates, docket numbers, currency amounts, and land area measurements accurately. Output ONLY the English translation.";

/// Protocol-driven AI endpoint configuration:
/// - `ApiFormat::OpenAiCompatible`: works with Together AI, OpenAI, OpenRouter, Groq, Ollama,
///   vLLM, SGLang, and local `llama.cpp` (`llama-server`).
/// - `ApiFormat::AnthropicMessages`: native `/v1/messages` + `/v1/models` for Anthropic Claude.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmConfig {
    pub api_format: ApiFormat,
    pub base_url: String,
    pub api_key: String,
    pub vision_model: String,
    pub text_model: String,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self::from_env()
    }
}

impl LlmConfig {
    pub fn from_env() -> Self {
        let env_format = std::env::var("AKSHAR_LLM_FORMAT")
            .or_else(|_| std::env::var("AKSHAR_LLM_PROVIDER"))
            .ok();
        let together_key = std::env::var("TOGETHER_API_KEY")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let anthropic_key = std::env::var("ANTHROPIC_API_KEY")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let openai_key = std::env::var("OPENAI_API_KEY")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let akshar_key = std::env::var("AKSHAR_OPENAI_API_KEY")
            .or_else(|_| std::env::var("AKSHAR_LLM_API_KEY"))
            .ok()
            .filter(|s| !s.trim().is_empty());
        let akshar_base = std::env::var("AKSHAR_OPENAI_BASE_URL")
            .or_else(|_| std::env::var("AKSHAR_LLM_BASE_URL"))
            .ok()
            .filter(|s| !s.trim().is_empty());

        let api_format = if let Some(fmt) = env_format {
            ApiFormat::from_str_lossy(&fmt)
        } else if akshar_base
            .as_deref()
            .is_some_and(|b| b.contains("anthropic.com"))
            || (akshar_base.is_none() && anthropic_key.is_some() && together_key.is_none())
        {
            ApiFormat::AnthropicMessages
        } else {
            ApiFormat::OpenAiCompatible
        };

        let base_url = akshar_base
            .clone()
            .or_else(|| {
                if api_format == ApiFormat::AnthropicMessages {
                    Some("https://api.anthropic.com".to_string())
                } else if together_key.is_some() {
                    Some("https://api.together.xyz/v1".to_string())
                } else if openai_key.is_some() {
                    Some("https://api.openai.com/v1".to_string())
                } else {
                    None
                }
            })
            .unwrap_or_default();

        let base_is_anthropic = akshar_base
            .as_deref()
            .is_none_or(|b| b.to_ascii_lowercase().contains("anthropic.com"));
        let base_is_together = akshar_base
            .as_deref()
            .is_none_or(|b| b.to_ascii_lowercase().contains("together.xyz"));
        let base_is_openai = akshar_base
            .as_deref()
            .is_none_or(|b| b.to_ascii_lowercase().contains("openai.com"));
        let scoped_env_key = match api_format {
            ApiFormat::AnthropicMessages if base_is_anthropic => anthropic_key,
            ApiFormat::OpenAiCompatible => {
                if base_is_together && together_key.is_some() {
                    together_key
                } else if base_is_openai {
                    openai_key
                } else {
                    None
                }
            }
            _ => None,
        };
        let api_key = akshar_key.or(scoped_env_key).unwrap_or_default();

        let vision_model = std::env::var("AKSHAR_VISION_MODEL").unwrap_or_default();
        let text_model = std::env::var("AKSHAR_TEXT_MODEL").unwrap_or_default();

        Self {
            api_format,
            base_url,
            api_key,
            vision_model,
            text_model,
        }
    }

    pub fn effective_base_url(&self) -> String {
        let trimmed = self.base_url.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            if self.api_format == ApiFormat::OpenAiCompatible
                && let Some(after_scheme) = trimmed
                    .strip_prefix("https://")
                    .or_else(|| trimmed.strip_prefix("http://"))
                && !after_scheme.contains('/')
            {
                return format!("{trimmed}/v1");
            }
            return trimmed.to_string();
        }
        match self.api_format {
            ApiFormat::AnthropicMessages => "https://api.anthropic.com".to_string(),
            ApiFormat::OpenAiCompatible => "https://api.openai.com/v1".to_string(),
        }
    }

    pub fn is_configured(&self) -> bool {
        !self.base_url.trim().is_empty() || !self.api_key.trim().is_empty()
    }

    pub fn to_settings_dto(&self) -> SettingsDto {
        SettingsDto {
            api_format: self.api_format,
            openai_base_url: self.base_url.clone(),
            openai_api_key_set: !self.api_key.trim().is_empty(),
            vision_model: self.vision_model.clone(),
            text_model: self.text_model.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct LlmResult {
    pub text: String,
    pub used_llm: bool,
    pub note: Option<String>,
}

#[derive(Debug, Clone)]
pub struct AksharLlmClient {
    config: LlmConfig,
}

#[derive(Debug, Deserialize)]
struct OpenAiChatResponse {
    choices: Vec<OpenAiChatChoice>,
}

#[derive(Debug, Deserialize)]
struct OpenAiChatChoice {
    message: OpenAiChatMessage,
}

#[derive(Debug, Deserialize)]
struct OpenAiChatMessage {
    content: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AnthropicMessageResponse {
    content: Vec<AnthropicContentBlock>,
}

#[derive(Debug, Deserialize)]
struct AnthropicContentBlock {
    #[serde(rename = "type")]
    block_type: String,
    text: Option<String>,
}

impl AksharLlmClient {
    pub fn new(config: LlmConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &LlmConfig {
        &self.config
    }

    pub fn is_configured(&self) -> bool {
        self.config.is_configured()
    }

    fn build_openai_client(&self) -> Client<OpenAIConfig> {
        let mut cfg = OpenAIConfig::new();
        let base = self.config.effective_base_url();
        if !base.is_empty() {
            cfg = cfg.with_api_base(base);
        }
        let key = if self.config.api_key.trim().is_empty() {
            "akshar-local-no-key"
        } else {
            self.config.api_key.trim()
        };
        cfg = cfg.with_api_key(key);
        Client::with_config(cfg)
    }

    /// Dynamically query the endpoint's live `/models` catalog (works for Together AI, OpenAI,
    /// Anthropic Claude, OpenRouter, Ollama, vLLM, SGLang, and local `llama.cpp` `llama-server`).
    pub async fn list_models(&self) -> Result<Vec<AvailableModelDto>> {
        let base = self.config.effective_base_url();
        if base.is_empty() {
            bail!("Base URL is required to fetch available models");
        }
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .build()?;

        let (url, req) = match self.config.api_format {
            ApiFormat::AnthropicMessages => {
                let u = if base.ends_with("/v1/models") {
                    base
                } else if base.ends_with("/v1") {
                    format!("{base}/models")
                } else {
                    format!("{base}/v1/models")
                };
                let r = http
                    .get(&u)
                    .header("x-api-key", self.config.api_key.trim())
                    .header("anthropic-version", "2023-06-01");
                (u, r)
            }
            ApiFormat::OpenAiCompatible => {
                let u = if base.ends_with("/models") {
                    base
                } else {
                    format!("{base}/models")
                };
                let mut r = http.get(&u);
                if !self.config.api_key.trim().is_empty() {
                    r = r.bearer_auth(self.config.api_key.trim());
                }
                (u, r)
            }
        };

        let resp = req
            .send()
            .await
            .with_context(|| format!("failed to fetch models from {url}"))?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            bail!("GET {url} returned HTTP {status}: {body}");
        }

        let val: Value = resp
            .json()
            .await
            .with_context(|| format!("invalid JSON from {url}"))?;

        let mut models = parse_models_response_for_base(&val, &url);
        // Sort Vision+Text models first, then Text-only, then alphabetically by ID
        models.sort_by(|a, b| {
            b.supports_vision
                .cmp(&a.supports_vision)
                .then_with(|| b.supports_text.cmp(&a.supports_text))
                .then_with(|| a.id.cmp(&b.id))
        });
        models.dedup_by(|a, b| a.id == b.id);
        Ok(models)
    }

    /// Lightweight connectivity check verifying credentials & model access.
    pub async fn test_connection(&self) -> Result<String> {
        if !self.is_configured() {
            bail!("AI endpoint is not configured yet (set a Base URL or API key).");
        }
        let model = if !self.config.text_model.trim().is_empty() {
            self.config.text_model.clone()
        } else if !self.config.vision_model.trim().is_empty() {
            self.config.vision_model.clone()
        } else {
            let fetched = self.list_models().await?;
            fetched
                .into_iter()
                .next()
                .map(|m| m.id)
                .ok_or_else(|| anyhow::anyhow!("No model selected and endpoint returned 0 models"))?
        };

        let reply = self
            .complete_text("Reply with exactly: OK", "Ping", &model, 0.0)
            .await?;
        Ok(format!(
            "Connected to {} ({}): {}",
            self.config.effective_base_url(),
            model,
            reply.chars().take(60).collect::<String>()
        ))
    }

    /// Multimodal Vision OCR over a PNG page or block crop.
    pub async fn vision_ocr_crop_or_page(&self, png_bytes: &[u8]) -> Result<LlmResult> {
        if !self.is_configured() {
            return Ok(LlmResult {
                text: String::new(),
                used_llm: false,
                note: Some(
                    "AI endpoint not configured (offline mode). Open AI Settings to set Base URL, format, and model."
                        .to_string(),
                ),
            });
        }
        let model = self.resolve_vision_model()?;
        let text = match self.config.api_format {
            ApiFormat::AnthropicMessages => {
                let b64 = BASE64.encode(png_bytes);
                let payload = build_anthropic_vision_payload(
                    &model,
                    VISION_SYSTEM_PROMPT,
                    "Transcribe the text in this cropped Nepali/English PDF image verbatim.",
                    &b64,
                );
                self.call_anthropic(payload).await?
            }
            ApiFormat::OpenAiCompatible => {
                const PREFIX: &str = "data:image/png;base64,";
                let mut data_url =
                    String::with_capacity(PREFIX.len() + png_bytes.len().div_ceil(3) * 4);
                data_url.push_str(PREFIX);
                BASE64.encode_string(png_bytes, &mut data_url);
                let payload = json!({
                    "model": model,
                    "temperature": 0.0,
                    "messages": [
                        { "role": "system", "content": VISION_SYSTEM_PROMPT },
                        {
                            "role": "user",
                            "content": [
                                {
                                    "type": "text",
                                    "text": "Transcribe the text in this cropped Nepali/English PDF image verbatim."
                                },
                                {
                                    "type": "image_url",
                                    "image_url": {
                                        "url": data_url,
                                        "detail": "high"
                                    }
                                }
                            ]
                        }
                    ]
                });
                self.call_openai_compat(payload).await?
            }
        };

        Ok(LlmResult {
            text,
            used_llm: true,
            note: None,
        })
    }

    pub async fn clean_ocr_typos(&self, block_text: &str) -> Result<LlmResult> {
        if !self.is_configured() {
            return Ok(LlmResult {
                text: block_text.to_string(),
                used_llm: false,
                note: Some(
                    "AI endpoint not configured; open AI Settings to set Base URL and pull models."
                        .to_string(),
                ),
            });
        }
        let model = self.resolve_text_model()?;
        let cleaned = self
            .complete_text(TYPO_CLEANUP_SYSTEM_PROMPT, block_text, &model, 0.0)
            .await?;
        let text = if cleaned.is_empty() {
            block_text.to_string()
        } else {
            cleaned
        };
        Ok(LlmResult {
            text,
            used_llm: true,
            note: None,
        })
    }

    pub async fn translate_to_english(&self, text: &str) -> Result<LlmResult> {
        if !self.is_configured() {
            return Ok(LlmResult {
                text: String::new(),
                used_llm: false,
                note: Some(
                    "AI endpoint not configured; open AI Settings to set Base URL and pull models."
                        .to_string(),
                ),
            });
        }
        let model = self.resolve_text_model()?;
        let translated = self
            .complete_text(TRANSLATE_SYSTEM_PROMPT, text, &model, 0.1)
            .await?;
        Ok(LlmResult {
            text: translated,
            used_llm: true,
            note: None,
        })
    }

    fn resolve_vision_model(&self) -> Result<String> {
        let m = self.config.vision_model.trim();
        if !m.is_empty() {
            return Ok(m.to_string());
        }
        let fallback = self.config.text_model.trim();
        if !fallback.is_empty() {
            return Ok(fallback.to_string());
        }
        bail!("No Vision OCR model selected — click 'Pull Available Models' in AI Settings")
    }

    fn resolve_text_model(&self) -> Result<String> {
        let m = self.config.text_model.trim();
        if !m.is_empty() {
            return Ok(m.to_string());
        }
        let fallback = self.config.vision_model.trim();
        if !fallback.is_empty() {
            return Ok(fallback.to_string());
        }
        bail!("No Text model selected — click 'Pull Available Models' in AI Settings")
    }

    async fn complete_text(
        &self,
        system_prompt: &str,
        user_text: &str,
        model: &str,
        temperature: f32,
    ) -> Result<String> {
        match self.config.api_format {
            ApiFormat::AnthropicMessages => {
                let payload = json!({
                    "model": model,
                    "max_tokens": 2048,
                    "temperature": temperature,
                    "system": system_prompt,
                    "messages": [
                        { "role": "user", "content": user_text }
                    ]
                });
                self.call_anthropic(payload).await
            }
            ApiFormat::OpenAiCompatible => {
                let payload = json!({
                    "model": model,
                    "temperature": temperature,
                    "messages": [
                        { "role": "system", "content": system_prompt },
                        { "role": "user", "content": user_text }
                    ]
                });
                self.call_openai_compat(payload).await
            }
        }
    }

    async fn call_openai_compat(&self, payload: Value) -> Result<String> {
        let client = self.build_openai_client();
        let chat = client.chat();
        let req_fut = chat.create_byot::<&Value, OpenAiChatResponse>(&payload);
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(120), req_fut)
            .await
            .map_err(|_| anyhow::anyhow!("OpenAI-compatible /v1/chat/completions request timed out after 120s"))?;
        match outcome {
            Ok(resp) => Ok(resp
                .choices
                .into_iter()
                .next()
                .and_then(|c| c.message.content)
                .unwrap_or_default()
                .trim()
                .to_string()),
            Err(err) => {
                let msg = err.to_string();
                if is_streaming_required_error(&msg) {
                    return self.call_openai_compat_stream(payload).await;
                }
                Err(anyhow::anyhow!(msg))
                    .context("OpenAI-compatible /v1/chat/completions request failed")
            }
        }
    }

    /// Streaming SSE fallback for OpenAI-compatible models/endpoints that require `"stream": true`.
    async fn call_openai_compat_stream(&self, mut payload: Value) -> Result<String> {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("stream".to_string(), Value::Bool(true));
        }
        let base = self.config.effective_base_url();
        let url = if base.ends_with("/chat/completions") {
            base
        } else {
            format!("{base}/chat/completions")
        };

        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(120))
            .build()?;
        let mut req = http.post(&url).json(&payload);
        if !self.config.api_key.trim().is_empty() {
            req = req.bearer_auth(self.config.api_key.trim());
        }

        let resp = req
            .send()
            .await
            .with_context(|| format!("streaming POST {url} failed"))?;
        let status = resp.status();
        let body = resp
            .text()
            .await
            .with_context(|| format!("failed to read streaming response body from {url}"))?;
        if !status.is_success() {
            bail!("Streaming /v1/chat/completions returned HTTP {status}: {body}");
        }

        parse_openai_sse_or_json(&body)
    }

    async fn call_anthropic(&self, payload: Value) -> Result<String> {
        let base = self.config.effective_base_url();
        let url = if base.ends_with("/v1/messages") {
            base
        } else if base.ends_with("/v1") {
            format!("{base}/messages")
        } else {
            format!("{base}/v1/messages")
        };

        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(90))
            .build()?;

        let resp = http
            .post(&url)
            .header("x-api-key", self.config.api_key.trim())
            .header("anthropic-version", "2023-06-01")
            .header("content-type", "application/json")
            .json(&payload)
            .send()
            .await
            .context("Anthropic /v1/messages HTTP request failed")?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            bail!("Anthropic API returned HTTP {status}: {body}");
        }

        let parsed: AnthropicMessageResponse = resp
            .json()
            .await
            .context("failed to parse Anthropic /v1/messages JSON")?;

        let combined: String = parsed
            .content
            .into_iter()
            .filter(|b| b.block_type == "text")
            .filter_map(|b| b.text)
            .collect::<Vec<_>>()
            .join("\n");

        Ok(combined.trim().to_string())
    }
}

/// Parse model list from OpenAI (`{ "data": [{ "id": ... }] }`), Together AI (top-level array
/// `[{ "id": ... }]`), Anthropic (`{ "data": [{ "id": ... }] }`), or `llama.cpp` (`{ "models": [...] }`).
pub fn parse_models_response(val: &Value) -> Vec<AvailableModelDto> {
    parse_models_response_for_base(val, "")
}

/// Parse `/models` payloads from Together AI, OpenRouter, OpenAI, Anthropic, Ollama, and
/// `llama.cpp` (`llama-server`), extracting live modality (`vision`/`text`) and pricing metadata,
/// and enriching major known model families with reference rates when omitted by the API.
pub fn parse_models_response_for_base(val: &Value, endpoint_url: &str) -> Vec<AvailableModelDto> {
    let url_is_local = is_local_endpoint(endpoint_url);

    // Collect auxiliary capabilities map from `models[]` (llama-server includes BOTH `data[]` and `models[]`)
    let mut aux_caps: std::collections::HashMap<String, (bool, bool)> =
        std::collections::HashMap::new();
    if let Some(arr) = val.get("models").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(name) = item
                .get("id")
                .or_else(|| item.get("name"))
                .or_else(|| item.get("model"))
                .and_then(|v| v.as_str())
                && let Some(caps) = item.get("capabilities").and_then(|v| v.as_array())
            {
                let has_vis = caps.iter().any(|c| {
                    c.as_str().is_some_and(|s| {
                        let l = s.to_ascii_lowercase();
                        l.contains("multimodal") || l.contains("vision") || l.contains("image")
                    })
                });
                let has_txt = caps.iter().any(|c| {
                    c.as_str().is_some_and(|s| {
                        let l = s.to_ascii_lowercase();
                        l.contains("completion") || l.contains("chat") || l.contains("text")
                    })
                });
                aux_caps.insert(name.trim().to_string(), (has_vis, has_txt));
            }
        }
    }

    let items = if let Some(arr) = val.as_array() {
        arr.as_slice()
    } else if let Some(arr) = val.get("data").and_then(|v| v.as_array()) {
        arr.as_slice()
    } else if let Some(arr) = val.get("models").and_then(|v| v.as_array()) {
        arr.as_slice()
    } else {
        &[]
    };

    items
        .iter()
        .filter_map(|item| {
            let id = item
                .get("id")
                .or_else(|| item.get("name"))
                .or_else(|| item.get("model"))
                .and_then(|v| v.as_str())?
                .trim()
                .to_string();
            if id.is_empty() {
                return None;
            }
            let owned_by = item
                .get("owned_by")
                .or_else(|| item.get("organization"))
                .and_then(|v| v.as_str())
                .map(ToString::to_string);

            let is_local = url_is_local
                || owned_by.as_deref().is_some_and(|o| {
                    let l = o.to_ascii_lowercase();
                    l.contains("llamacpp") || l.contains("ollama") || l == "local"
                });

            // 1. Live modality detection from `architecture.input_modalities` (OpenRouter / llama-server)
            let mut explicit_vision: Option<bool> = None;
            let mut explicit_text: Option<bool> = None;

            if let Some(mods) = item
                .get("architecture")
                .and_then(|a| a.get("input_modalities"))
                .and_then(|m| m.as_array())
            {
                let has_img = mods.iter().any(|m| {
                    m.as_str()
                        .is_some_and(|s| s.eq_ignore_ascii_case("image") || s.eq_ignore_ascii_case("vision"))
                });
                let has_txt = mods
                    .iter()
                    .any(|m| m.as_str().is_some_and(|s| s.eq_ignore_ascii_case("text")));
                explicit_vision = Some(has_img);
                explicit_text = Some(has_txt);
            }

            if let Some(caps) = item.get("capabilities").and_then(|v| v.as_array()) {
                let has_vis = caps.iter().any(|c| {
                    c.as_str().is_some_and(|s| {
                        let l = s.to_ascii_lowercase();
                        l.contains("multimodal") || l.contains("vision") || l.contains("image")
                    })
                });
                let has_txt = caps.iter().any(|c| {
                    c.as_str().is_some_and(|s| {
                        let l = s.to_ascii_lowercase();
                        l.contains("completion") || l.contains("chat") || l.contains("text")
                    })
                });
                if has_vis {
                    explicit_vision = Some(true);
                }
                if has_txt {
                    explicit_text = Some(true);
                }
            }

            if let Some(&(aux_vis, aux_txt)) = aux_caps.get(&id) {
                if aux_vis {
                    explicit_vision = Some(true);
                }
                if aux_txt && explicit_text.is_none() {
                    explicit_text = Some(true);
                }
            }

            // Detect non-text utility models (`type`: embedding / rerank / image / audio)
            let model_type_lower = item
                .get("type")
                .and_then(|v| v.as_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            let is_non_chat_type = matches!(
                model_type_lower.as_str(),
                "embedding" | "rerank" | "image" | "audio" | "moderation" | "video"
            );

            // 2. Live pricing extraction (Together AI USD/1M OR OpenRouter USD/token)
            let (mut inp_cost, mut out_cost) = extract_live_pricing(item);
            let mut pricing_estimated = false;

            if is_local {
                inp_cost = Some(0.0);
                out_cost = Some(0.0);
                pricing_estimated = false;
            }

            // 3. Fallback enrichment for known model families when endpoint omits modality/pricing
            let (inferred_vis, inferred_txt, ref_pricing) = infer_model_capabilities_and_pricing(&id);
            let supports_vision = explicit_vision.unwrap_or(inferred_vis && !is_non_chat_type);
            let supports_text = explicit_text.unwrap_or(inferred_txt && !is_non_chat_type);

            if !is_local && inp_cost.is_none() && out_cost.is_none()
                && let Some((ri, ro)) = ref_pricing
            {
                inp_cost = Some(ri);
                out_cost = Some(ro);
                pricing_estimated = true;
            }

            let context_length = item
                .get("context_length")
                .or_else(|| item.get("context_window"))
                .or_else(|| item.get("max_model_len"))
                .or_else(|| item.get("meta").and_then(|m| m.get("n_ctx_train")))
                .and_then(|v| v.as_u64())
                .and_then(|n| u32::try_from(n).ok());

            Some(AvailableModelDto {
                id,
                owned_by,
                supports_vision,
                supports_text,
                is_local,
                input_cost_per_mtok: inp_cost,
                output_cost_per_mtok: out_cost,
                pricing_estimated,
                context_length,
            })
        })
        .collect()
}

fn is_local_endpoint(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("://127.0.0.1")
        || lower.contains("://localhost")
        || lower.contains("://[::1]")
        || lower.contains("://0.0.0.0")
        || lower.contains(".local:")
        || lower.contains(".local/")
}

fn parse_json_f64(v: &Value) -> Option<f64> {
    if let Some(f) = v.as_f64() {
        Some(f)
    } else if let Some(s) = v.as_str() {
        s.trim().parse::<f64>().ok()
    } else {
        None
    }
}

fn extract_live_pricing(item: &Value) -> (Option<f64>, Option<f64>) {
    let Some(pricing) = item.get("pricing").and_then(|v| v.as_object()) else {
        return (None, None);
    };
    // Together AI: { "input": 0.2, "output": 0.6 } (already USD per 1M tokens)
    if let (Some(inp), Some(out)) = (
        pricing.get("input").and_then(parse_json_f64),
        pricing.get("output").and_then(parse_json_f64),
    ) {
        return (Some(inp), Some(out));
    }
    // OpenRouter: { "prompt": "0.000003", "completion": "0.000015" } (USD per single token -> * 1M)
    if let (Some(prompt), Some(completion)) = (
        pricing.get("prompt").and_then(parse_json_f64),
        pricing.get("completion").and_then(parse_json_f64),
    ) {
        return (Some(prompt * 1_000_000.0), Some(completion * 1_000_000.0));
    }
    (None, None)
}

/// Infer `(supports_vision, supports_text, Option<(input_usd_per_1m, output_usd_per_1m)>)`
/// for well-known model families when the endpoint's `/models` JSON omits capability or pricing fields.
fn infer_model_capabilities_and_pricing(id: &str) -> (bool, bool, Option<(f64, f64)>) {
    let l = id.to_ascii_lowercase();

    // Non-text models (embeddings, audio, image generation, moderation, rerank)
    if l.contains("embedding")
        || l.contains("embed-")
        || l.contains("bge-")
        || l.contains("rerank")
        || l.contains("whisper")
        || l.contains("tts-")
        || l.contains("dall-e")
        || l.contains("flux")
        || l.contains("stable-diffusion")
        || l.contains("moderation")
    {
        return (false, false, None);
    }

    // Anthropic Claude
    if l.contains("claude-opus-4") {
        return (true, true, Some((15.0, 75.0)));
    }
    if l.contains("claude-sonnet-4") || l.contains("claude-3-7-sonnet") || l.contains("claude-3-5-sonnet") {
        return (true, true, Some((3.0, 15.0)));
    }
    if l.contains("claude-haiku-4") || l.contains("claude-3-5-haiku") {
        return (true, true, Some((0.80, 4.0)));
    }
    if l.contains("claude-3-opus") {
        return (true, true, Some((15.0, 75.0)));
    }
    if l.contains("claude-3-haiku") {
        return (true, true, Some((0.25, 1.25)));
    }
    if l.contains("claude-") {
        return (true, true, None);
    }

    // OpenAI
    if l.contains("gpt-4o-mini") {
        return (true, true, Some((0.15, 0.60)));
    }
    if l.contains("gpt-4o") {
        return (true, true, Some((2.50, 10.0)));
    }
    if l.contains("gpt-4.1-nano") {
        return (true, true, Some((0.10, 0.40)));
    }
    if l.contains("gpt-4.1-mini") {
        return (true, true, Some((0.40, 1.60)));
    }
    if l.contains("gpt-4.1") {
        return (true, true, Some((2.0, 8.0)));
    }
    if l.contains("gpt-5-nano") {
        return (true, true, Some((0.05, 0.40)));
    }
    if l.contains("gpt-5-mini") {
        return (true, true, Some((0.25, 2.0)));
    }
    if l.contains("gpt-5") {
        return (true, true, Some((1.25, 10.0)));
    }
    if l.contains("o4-mini") {
        return (true, true, Some((1.10, 4.40)));
    }
    if l.contains("o3-mini") {
        return (false, true, Some((1.10, 4.40)));
    }
    if l.starts_with("o3") || l.contains("/o3") {
        return (true, true, Some((2.0, 8.0)));
    }
    if l.contains("gpt-3.5") {
        return (false, true, Some((0.50, 1.50)));
    }

    // Google Gemini
    if l.contains("gemini-2.5-pro") {
        return (true, true, Some((1.25, 10.0)));
    }
    if l.contains("gemini-2.5-flash") || l.contains("gemini-2.0-flash") {
        return (true, true, Some((0.15, 0.60)));
    }
    if l.contains("gemini-") {
        return (true, true, None);
    }

    // Open-weight VLMs (Qwen VL, Llama 3.2/4 Vision, Pixtral, Gemma 3, LLaVA, InternVL, MiniCPM-V)
    let is_known_vlm = l.contains("-vl")
        || l.contains("_vl")
        || l.contains("vision")
        || l.contains("pixtral")
        || l.contains("llava")
        || l.contains("internvl")
        || l.contains("minicpm-v")
        || l.contains("llama-4")
        || l.contains("gemma-3-12b")
        || l.contains("gemma-3-27b")
        || l.contains("gemma-3-4b")
        || l.contains("qvq");

    if is_known_vlm {
        let pricing = if l.contains("qwen2.5-vl-72b") {
            Some((1.95, 8.0))
        } else if l.contains("qwen2.5-vl-7b") {
            Some((0.20, 0.60))
        } else if l.contains("llama-4-scout") {
            Some((0.18, 0.59))
        } else if l.contains("llama-4-maverick") {
            Some((0.27, 0.85))
        } else if l.contains("llama-3.2-90b-vision") {
            Some((1.20, 1.20))
        } else if l.contains("llama-3.2-11b-vision") {
            Some((0.18, 0.18))
        } else {
            None
        };
        return (true, true, pricing);
    }

    // Open-weight text-only reference rates
    let text_pricing = if l.contains("deepseek-r1") {
        Some((0.55, 2.19))
    } else if l.contains("deepseek-v3") {
        Some((0.27, 1.10))
    } else if l.contains("llama-3.3-70b") {
        Some((0.88, 0.88))
    } else if l.contains("qwen2.5-72b") {
        Some((1.20, 1.20))
    } else if l.contains("qwen2.5-7b") {
        Some((0.30, 0.30))
    } else {
        None
    };

    (false, true, text_pricing)
}

/// Returns `true` only when an OpenAI-compatible error message explicitly indicates the model
/// requires `"stream": true` (avoiding spurious retries on unrelated HTTP/2 stream resets).
pub fn is_streaming_required_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("streaming_required")
        || lower.contains("only supports streaming")
        || lower.contains("must be streamed")
        || lower.contains("set \"stream\": true")
        || lower.contains("requires streaming")
}

/// Parse an OpenAI-compatible Server-Sent Events (`text/event-stream`) response body or
/// fall back to standard non-streaming JSON if the server ignored `stream: true`.
/// Propagates mid-stream `{"error": ...}` frames as errors.
pub fn parse_openai_sse_or_json(body: &str) -> Result<String> {
    let trimmed = body.trim();
    // Direct JSON fallback
    if trimmed.starts_with('{') {
        if let Ok(val) = serde_json::from_str::<Value>(trimmed)
            && let Some(err) = val.get("error")
        {
            let msg = err
                .get("message")
                .and_then(|m| m.as_str())
                .map(ToString::to_string)
                .unwrap_or_else(|| err.to_string());
            bail!("OpenAI-compatible error response: {msg}");
        }
        if let Ok(parsed) = serde_json::from_str::<OpenAiChatResponse>(trimmed) {
            return Ok(parsed
                .choices
                .into_iter()
                .next()
                .and_then(|c| c.message.content)
                .unwrap_or_default()
                .trim()
                .to_string());
        }
    }

    let mut acc = String::new();
    for line in body.lines() {
        let l = line.trim();
        let Some(data) = l.strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        if let Ok(chunk) = serde_json::from_str::<Value>(data) {
            if let Some(err) = chunk.get("error") {
                let msg = err
                    .get("message")
                    .and_then(|m| m.as_str())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| err.to_string());
                bail!("OpenAI-compatible SSE error frame: {msg}");
            }
            if let Some(choices) = chunk.get("choices").and_then(|c| c.as_array())
                && let Some(first) = choices.first()
            {
                if let Some(delta_text) = first
                    .get("delta")
                    .and_then(|d| d.get("content"))
                    .and_then(|c| c.as_str())
                {
                    acc.push_str(delta_text);
                } else if let Some(msg_text) = first
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(|c| c.as_str())
                {
                    acc.push_str(msg_text);
                }
            }
        }
    }
    Ok(acc.trim().to_string())
}

/// Build a user prompt for post-OCR Devanagari repair, optionally prepending retrieved
/// `(corrupt_text, verified_text)` few-shot examples (e.g. from `CharBM25`).
pub fn build_ocr_repair_prompt_with_examples(
    noisy_text: &str,
    few_shot_examples: &[(String, String)],
) -> String {
    if few_shot_examples.is_empty() {
        return noisy_text.to_string();
    }
    let mut out =
        String::from("Verified correction examples (preserve digits and archaic spellings verbatim):\n");
    for (idx, (corrupt, verified)) in few_shot_examples.iter().enumerate() {
        out.push_str(&format!(
            "{}. Noisy: {corrupt}\n   Corrected: {verified}\n",
            idx + 1
        ));
    }
    out.push_str("\nRepair the following OCR text:\n");
    out.push_str(noisy_text);
    out
}

pub fn build_anthropic_vision_payload(
    model: &str,
    system_prompt: &str,
    user_prompt: &str,
    png_base64: &str,
) -> Value {
    json!({
        "model": model,
        "max_tokens": 2048,
        "temperature": 0.0,
        "system": system_prompt,
        "messages": [
            {
                "role": "user",
                "content": [
                    {
                        "type": "image",
                        "source": {
                            "type": "base64",
                            "media_type": "image/png",
                            "data": png_base64
                        }
                    },
                    {
                        "type": "text",
                        "text": user_prompt
                    }
                ]
            }
        ]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn degrades_gracefully_when_unconfigured() {
        let client = AksharLlmClient::new(LlmConfig {
            api_format: ApiFormat::OpenAiCompatible,
            base_url: String::new(),
            api_key: String::new(),
            vision_model: String::new(),
            text_model: String::new(),
        });
        assert!(!client.is_configured());
        let ocr = client.vision_ocr_crop_or_page(b"fake-png").await.unwrap();
        assert!(!ocr.used_llm);
    }

    #[test]
    fn parses_together_openai_anthropic_and_llamacpp_model_lists() {
        // Together AI returns top-level array with live USD/1M pricing
        let together = json!([{
            "id": "Qwen/Qwen2.5-VL-72B-Instruct",
            "organization": "Qwen",
            "type": "chat",
            "pricing": { "input": 1.95, "output": 8.0 }
        }]);
        let t_models = parse_models_response_for_base(&together, "https://api.together.xyz/v1/models");
        assert_eq!(t_models[0].id, "Qwen/Qwen2.5-VL-72B-Instruct");
        assert!(t_models[0].supports_vision);
        assert!(t_models[0].supports_text);
        assert_eq!(t_models[0].input_cost_per_mtok, Some(1.95));
        assert!(!t_models[0].pricing_estimated);

        // Anthropic / OpenAI /v1/models enriched with vision + estimated pricing
        let anthropic = json!({"data": [{"id": "claude-sonnet-4-20250514", "owned_by": "anthropic"}]});
        let a_models = parse_models_response_for_base(&anthropic, "https://api.anthropic.com/v1/models");
        assert_eq!(a_models[0].id, "claude-sonnet-4-20250514");
        assert!(a_models[0].supports_vision);
        assert!(a_models[0].supports_text);
        assert!(a_models[0].pricing_estimated);
        assert_eq!(a_models[0].input_cost_per_mtok, Some(3.0));

        // llama-server dual { data: [{ architecture: { input_modalities } }], models: [{ capabilities }] }
        let llama = json!({
            "models": [{"name": "qwen3.8-flash-next", "capabilities": ["completion", "multimodal"]}],
            "data": [{
                "id": "qwen3.8-flash-next",
                "owned_by": "llamacpp",
                "architecture": {"input_modalities": ["text", "image"], "output_modalities": ["text"]}
            }]
        });
        let l_models = parse_models_response_for_base(&llama, "http://127.0.0.1:8101/v1/models");
        assert_eq!(l_models[0].id, "qwen3.8-flash-next");
        assert!(l_models[0].supports_vision);
        assert!(l_models[0].supports_text);
        assert!(l_models[0].is_local);
        assert_eq!(l_models[0].cost_label(), "Local · Free ($0)");
    }

    #[test]
    fn parses_openai_sse_stream_chunks_with_devanagari() {
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"reasoning_content\":\"thinking...\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"नेपाल \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"सरकार\"}}]}\n\n",
            "data: [DONE]\n"
        );
        assert_eq!(parse_openai_sse_or_json(sse).unwrap(), "नेपाल सरकार");
    }

    #[test]
    fn issue36_sse_error_frames_and_narrow_streaming_retry() {
        let sse_err = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n",
            "data: {\"error\":{\"message\":\"context length exceeded\"}}\n\n"
        );
        let err = parse_openai_sse_or_json(sse_err).unwrap_err();
        assert!(err.to_string().contains("context length exceeded"));

        let json_err = r#"{"error":{"message":"invalid model"}}"#;
        assert!(parse_openai_sse_or_json(json_err).unwrap_err().to_string().contains("invalid model"));

        assert!(is_streaming_required_error(
            "400 Bad Request: This model only supports streaming. Set \"stream\": true. (code: streaming_required)"
        ));
        assert!(!is_streaming_required_error(
            "error sending request: http2 stream closed unexpectedly"
        ));
    }

    #[test]
    fn builds_ocr_repair_prompt_with_and_without_few_shot_examples() {
        assert_eq!(
            build_ocr_repair_prompt_with_examples("कायालय", &[]),
            "कायालय"
        );

        let examples = vec![
            ("विक्रि".to_string(), "बिक्री".to_string()),
            ("मिति २०८१".to_string(), "मिति २०८१".to_string()),
        ];
        let prompt = build_ocr_repair_prompt_with_examples("कायालय २०८२", &examples);
        assert!(prompt.contains("1. Noisy: विक्रि\n   Corrected: बिक्री\n"));
        assert!(prompt.contains("2. Noisy: मिति २०८१\n   Corrected: मिति २०८१\n"));
        assert!(prompt.ends_with("Repair the following OCR text:\nकायालय २०८२"));
    }
}
