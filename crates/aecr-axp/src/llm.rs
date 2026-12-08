//! BYOK OpenAI-compatible LLM configuration, SSRF-hardened endpoint validation,
//! bounded HTTP/SSE transport, and thin 5-meta-tool agent loop over [`AecAxpHost`].

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axp_proto::SessionId;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;
use url::Url;

use crate::error::AecrAxpError;
use crate::meta_tools::AecAxpHost;

/// Default maximum number of tool-calling rounds per chat turn.
const DEFAULT_MAX_TOOL_ROUNDS: usize = 8;

/// Default sampling temperature for BIM engineering assistant turns.
const DEFAULT_TEMPERATURE: f32 = 0.2;

/// Default synchronous wait duration (ms) when the model invokes `run_tool`.
pub(crate) const DEFAULT_RUN_TOOL_WAIT_MS: u64 = 10_000;

/// TCP/TLS connect timeout for outbound BYOK LLM HTTP requests.
pub const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Total request timeout for [`test_connection`] endpoint probes.
pub const HTTP_PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// Total request timeout for BYOK `/chat/completions` rounds.
pub const HTTP_CHAT_TIMEOUT: Duration = Duration::from_secs(120);

/// Maximum HTTP response body size (8 MiB) accepted from an LLM endpoint.
pub const MAX_LLM_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

/// Maximum UTF-8 character length for streaming tool summary and detail previews.
pub(crate) const MAX_STREAM_PREVIEW_CHARS: usize = 240;

/// Destructive capability requiring explicit human approval (blocked from autonomous commits).
pub(crate) const APPROVAL_GATED_COMMIT_CAPABILITY: &str = "aec.stage_spatial_diff_commit";

/// Camera control capability gated by [`LlmConfig::allow_camera_control`].
pub(crate) const CAMERA_CONTROL_CAPABILITY: &str = "aec.set_camera";

static ATOMIC_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// System prompt instructing the BYOK model to operate through the 5 AXP meta-tools.
const META_TOOL_SYSTEM_PROMPT: &str = "\
You are AECR's pure-Rust BIM, structural, MEP, civil, coordination, 4D schedule, and 5D cost AI Assistant.
Use the 5 AXP meta-tools (`find_tools`, `inspect_tools`, `read_state`, `run_tool`, `read_artifact`) to inspect and update the BIM model.
Exact `read_state` URIs:
- `state://project/summary`
- `state://selection/active`
- `state://viewport/camera`
- `state://document/history`
- `state://coordination/summary`
- `state://verification/status`
- `state://timeliner/status`
- `state://civil/summary`
- `state://drawing/review`
- `state://workspace/files`
Rules:
1. Use SI meters (`m`) for spatial positions and dimensions (`origin_m`, `size_m`, `delta_m`).
2. Doors and windows require a valid `host_id` referencing an existing wall or host solid.
3. Never attempt autonomous `aec.stage_spatial_diff_commit` commits (`dry_run: true` only for preview).
Reply concisely in the user's language.";

/// Preconfigured OpenAI-compatible LLM endpoint preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmProviderPreset {
    /// Local Blazr inference server (`http://127.0.0.1:8080/v1`).
    BlazrLocal,
    /// Local Ollama daemon (`http://localhost:11434/v1`).
    OllamaLocal,
    /// Ollama Cloud endpoint (`https://ollama.com/v1`).
    OllamaCloud,
    /// OpenAI API endpoint (`https://api.openai.com/v1`).
    OpenAi,
    /// User-supplied OpenAI-compatible endpoint.
    Custom,
}

impl LlmProviderPreset {
    /// Ordered slice of all available [`LlmProviderPreset`] variants.
    #[must_use]
    pub const fn all() -> &'static [Self] {
        &[
            Self::BlazrLocal,
            Self::OllamaLocal,
            Self::OllamaCloud,
            Self::OpenAi,
            Self::Custom,
        ]
    }

    /// Returns the human-readable display label for this preset.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::BlazrLocal => "Blazr (Local)",
            Self::OllamaLocal => "Ollama (Local)",
            Self::OllamaCloud => "Ollama Cloud",
            Self::OpenAi => "OpenAI",
            Self::Custom => "Custom",
        }
    }

    /// Returns the default OpenAI-compatible base URL for this preset.
    #[must_use]
    pub const fn default_base_url(self) -> &'static str {
        match self {
            Self::BlazrLocal | Self::Custom => "http://127.0.0.1:8080/v1",
            Self::OllamaLocal => "http://localhost:11434/v1",
            Self::OllamaCloud => "https://ollama.com/v1",
            Self::OpenAi => "https://api.openai.com/v1",
        }
    }

    /// Returns the default model identifier for this preset.
    #[must_use]
    pub const fn default_model(self) -> &'static str {
        match self {
            Self::BlazrLocal | Self::Custom => "default",
            Self::OllamaLocal => "qwen2.5-coder:14b",
            Self::OllamaCloud => "deepseek-v4.1-flash:cloud",
            Self::OpenAi => "gpt-4o",
        }
    }

    /// Returns the default context limit in tokens for this preset.
    #[must_use]
    pub const fn default_context_limit_tokens(self) -> usize {
        match self {
            Self::OllamaCloud | Self::OpenAi | Self::Custom => 128_000,
            Self::OllamaLocal | Self::BlazrLocal => 8_192,
        }
    }

    /// Detects a known preset from a base URL, falling back to [`Self::Custom`].
    #[must_use]
    pub fn detect_from_url(base_url: &str) -> Self {
        let trimmed = base_url.trim().trim_end_matches('/');
        if trimmed == Self::OllamaCloud.default_base_url() {
            Self::OllamaCloud
        } else if trimmed == Self::OllamaLocal.default_base_url() {
            Self::OllamaLocal
        } else if trimmed == Self::OpenAi.default_base_url() {
            Self::OpenAi
        } else if trimmed == Self::BlazrLocal.default_base_url() {
            Self::BlazrLocal
        } else {
            Self::Custom
        }
    }
}

/// Secret credential wrapper that always masks its value in `Debug` and `Display` output.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RedactedSecret(String);

impl RedactedSecret {
    /// Wraps a secret string so it is never formatted into logs or error strings.
    #[must_use]
    pub fn new(secret: impl Into<String>) -> Self {
        Self(secret.into())
    }

    /// Exposes the raw secret string solely for constructing outbound authorization headers.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Returns `true` if the underlying secret string is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl From<String> for RedactedSecret {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for RedactedSecret {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

impl fmt::Debug for RedactedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl fmt::Display for RedactedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Returns `true` when `host` (with or without brackets on `::1`) is an allowed loopback target.
fn is_loopback_endpoint_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host == "127.0.0.1"
        || host == "[::1]"
        || host == "::1"
}

/// Validates and normalizes an OpenAI-compatible LLM base URL with strict SSRF protection.
///
/// Allows `https://` for remote hosts and `http://` strictly for loopback hosts
/// (`localhost`, `127.0.0.1`, `[::1]`). Rejects empty strings, malformed URLs, embedded
/// userinfo credentials, query parameters, fragments, and non-HTTP(S) schemes.
pub fn validate_base_url(url: &str) -> Result<Url, AecrAxpError> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err(AecrAxpError::InvalidInput(
            "LLM base_url must not be empty".to_owned(),
        ));
    }

    let parsed = Url::parse(trimmed).map_err(|err| {
        AecrAxpError::InvalidInput(format!("malformed LLM base_url `{trimmed}`: {err}"))
    })?;

    if parsed.cannot_be_a_base() {
        return Err(AecrAxpError::InvalidInput(format!(
            "LLM base_url `{trimmed}` is missing a host authority"
        )));
    }

    let scheme = parsed.scheme();
    if scheme != "https" && scheme != "http" {
        return Err(AecrAxpError::InvalidInput(format!(
            "unsupported LLM base_url scheme `{scheme}`: only https:// (or loopback http://) is allowed"
        )));
    }

    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(AecrAxpError::InvalidInput(
            "LLM base_url must not contain embedded userinfo credentials".to_owned(),
        ));
    }

    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(AecrAxpError::InvalidInput(
            "LLM base_url must not contain query parameters or fragments".to_owned(),
        ));
    }

    let host = parsed.host_str().filter(|h| !h.is_empty()).ok_or_else(|| {
        AecrAxpError::InvalidInput("LLM base_url is missing a valid host".to_owned())
    })?;

    if scheme == "http" && !is_loopback_endpoint_host(host) {
        return Err(AecrAxpError::InvalidInput(format!(
            "insecure http:// base_url is only allowed for loopback hosts (localhost, 127.0.0.1, [::1]), got `{host}`"
        )));
    }

    let normalized_raw = trimmed.trim_end_matches('/');
    if normalized_raw.len() == trimmed.len() {
        return Ok(parsed);
    }
    Url::parse(normalized_raw).map_err(|err| {
        AecrAxpError::InvalidInput(format!("malformed LLM base_url `{trimmed}`: {err}"))
    })
}

/// Joins `base_url` and `suffix` without introducing duplicate path slashes.
pub(crate) fn join_endpoint(base_url: &Url, suffix: &str) -> String {
    let base = base_url.as_str().trim_end_matches('/');
    let rel = suffix.trim_start_matches('/');
    format!("{base}/{rel}")
}

/// Builds a hardened HTTP client with redirects disabled and explicit connect/request timeouts.
pub(crate) fn build_http_client(timeout: Duration) -> Result<reqwest::Client, AecrAxpError> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(HTTP_CONNECT_TIMEOUT)
        .timeout(timeout)
        .build()
        .map_err(|err| AecrAxpError::Llm(format!("failed to build HTTP client: {err}")))
}

/// Reads an HTTP response body as UTF-8 while enforcing an upper `max_bytes` cap.
pub async fn read_bounded_body(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<String, AecrAxpError> {
    if let Some(content_len) = resp.content_length()
        && content_len > max_bytes as u64
    {
        return Err(AecrAxpError::Llm(format!(
            "HTTP response body exceeds {max_bytes} byte limit (Content-Length: {content_len})"
        )));
    }

    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|err| AecrAxpError::Llm(format!("failed to read HTTP body: {err}")))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(AecrAxpError::Llm(format!(
                "HTTP response body exceeds {max_bytes} byte limit"
            )));
        }
        buf.extend_from_slice(&chunk);
    }

    String::from_utf8(buf)
        .map_err(|err| AecrAxpError::Llm(format!("HTTP response body is not valid UTF-8: {err}")))
}

/// Atomically writes `bytes` to `path` via a unique sibling temp file, `sync_all`,
/// `0600` permissions on Unix, and `rename`.
pub(crate) fn write_private_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), AecrAxpError> {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            AecrAxpError::Filesystem(format!(
                "target path `{}` must include a valid UTF-8 filename",
                path.display()
            ))
        })?;

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|err| {
            AecrAxpError::Filesystem(format!(
                "failed to create directory `{}`: {err}",
                parent.display()
            ))
        })?;
    }

    let seq = ATOMIC_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(".{file_name}.tmp.{}.{seq}", std::process::id());
    let tmp_path = path.with_file_name(tmp_name);

    let write_res = (|| -> Result<(), AecrAxpError> {
        let mut file = open_private_new_file(&tmp_path)?;
        file.write_all(bytes).map_err(|err| {
            AecrAxpError::Filesystem(format!(
                "failed to write temp file `{}`: {err}",
                tmp_path.display()
            ))
        })?;
        file.sync_all().map_err(|err| {
            AecrAxpError::Filesystem(format!(
                "failed to sync temp file `{}`: {err}",
                tmp_path.display()
            ))
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))
                .map_err(|err| {
                    AecrAxpError::Filesystem(format!(
                        "failed to set 0600 permissions on `{}`: {err}",
                        tmp_path.display()
                    ))
                })?;
        }
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }

    std::fs::rename(&tmp_path, path).map_err(|err| {
        let _ = std::fs::remove_file(&tmp_path);
        AecrAxpError::Filesystem(format!(
            "failed to atomically rename `{}` to `{}`: {err}",
            tmp_path.display(),
            path.display()
        ))
    })
}

#[cfg(unix)]
fn open_private_new_file(path: &Path) -> Result<std::fs::File, AecrAxpError> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|err| {
            AecrAxpError::Filesystem(format!(
                "failed to create private temp file `{}`: {err}",
                path.display()
            ))
        })
}

#[cfg(not(unix))]
fn open_private_new_file(path: &Path) -> Result<std::fs::File, AecrAxpError> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|err| {
            AecrAxpError::Filesystem(format!(
                "failed to create private temp file `{}`: {err}",
                path.display()
            ))
        })
}

const fn default_max_tool_rounds() -> usize {
    DEFAULT_MAX_TOOL_ROUNDS
}

const fn default_temperature() -> f32 {
    DEFAULT_TEMPERATURE
}

const fn default_context_limit_tokens() -> usize {
    128_000
}

const fn default_allow_camera_control() -> bool {
    true
}

/// Configuration for a BYOK OpenAI-compatible LLM endpoint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LlmConfig {
    /// Active provider preset.
    pub preset: LlmProviderPreset,
    /// OpenAI-compatible API base URL (without `/chat/completions`).
    pub base_url: String,
    /// Optional bearer API key sent in `Authorization: Bearer <key>`.
    pub api_key: Option<RedactedSecret>,
    /// Model name passed in the `model` request field.
    pub model: String,
    /// Maximum number of tool-execution rounds before aborting the loop.
    #[serde(default = "default_max_tool_rounds")]
    pub max_tool_rounds: usize,
    /// Sampling temperature passed to `/chat/completions`.
    #[serde(default = "default_temperature")]
    pub temperature: f32,
    /// Context limit in tokens used for budget tracking and automatic compaction.
    #[serde(
        default = "default_context_limit_tokens",
        alias = "context_window_tokens"
    )]
    pub context_limit_tokens: usize,
    /// Whether the AI Assistant may invoke `aec.set_camera` to control the viewport camera.
    #[serde(default = "default_allow_camera_control")]
    pub allow_camera_control: bool,
    /// Whether `api_key` was loaded from environment variables and must never be persisted.
    #[serde(skip)]
    pub api_key_from_env: bool,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self::from_preset(LlmProviderPreset::OllamaLocal)
    }
}

impl LlmConfig {
    /// Builds a configuration populated with defaults for `preset`.
    #[must_use]
    pub fn from_preset(preset: LlmProviderPreset) -> Self {
        Self {
            preset,
            base_url: preset.default_base_url().to_owned(),
            api_key: None,
            model: preset.default_model().to_owned(),
            max_tool_rounds: DEFAULT_MAX_TOOL_ROUNDS,
            temperature: DEFAULT_TEMPERATURE,
            context_limit_tokens: preset.default_context_limit_tokens(),
            allow_camera_control: true,
            api_key_from_env: false,
        }
    }

    /// Builds a configuration from process environment variables.
    ///
    /// Reads `AECR_LLM_BASE_URL`, `AECR_LLM_MODEL`, `AECR_LLM_ALLOW_CAMERA_CONTROL`,
    /// and strictly scoped API keys: `AECR_LLM_API_KEY` applies to any preset,
    /// `OLLAMA_API_KEY` applies only to [`LlmProviderPreset::OllamaCloud`], and
    /// `OPENAI_API_KEY` applies only to [`LlmProviderPreset::OpenAi`].
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_env_lookup(|key| std::env::var(key).ok())
    }

    /// Builds a configuration using a custom environment-variable lookup closure.
    #[must_use]
    pub fn from_env_lookup<F>(mut lookup: F) -> Self
    where
        F: FnMut(&str) -> Option<String>,
    {
        let non_empty = |val: Option<String>| -> Option<String> {
            val.and_then(|s| {
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    None
                } else if trimmed.len() == s.len() {
                    Some(s)
                } else {
                    Some(trimmed.to_owned())
                }
            })
        };

        let aecr_url = non_empty(lookup("AECR_LLM_BASE_URL"));
        let aecr_key = non_empty(lookup("AECR_LLM_API_KEY"));
        let ollama_key = non_empty(lookup("OLLAMA_API_KEY"));
        let openai_key = non_empty(lookup("OPENAI_API_KEY"));
        let aecr_model = non_empty(lookup("AECR_LLM_MODEL"));
        let allow_camera_control =
            non_empty(lookup("AECR_LLM_ALLOW_CAMERA_CONTROL")).is_none_or(|raw| {
                !matches!(
                    raw.to_ascii_lowercase().as_str(),
                    "0" | "false" | "no" | "off"
                )
            });

        let preset = if let Some(ref url) = aecr_url {
            LlmProviderPreset::detect_from_url(url)
        } else if ollama_key.is_some() {
            LlmProviderPreset::OllamaCloud
        } else if openai_key.is_some() {
            LlmProviderPreset::OpenAi
        } else {
            LlmProviderPreset::OllamaLocal
        };

        let base_url = aecr_url.unwrap_or_else(|| preset.default_base_url().to_owned());
        let api_key = match preset {
            LlmProviderPreset::OllamaCloud => aecr_key.or(ollama_key),
            LlmProviderPreset::OpenAi => aecr_key.or(openai_key),
            LlmProviderPreset::OllamaLocal
            | LlmProviderPreset::BlazrLocal
            | LlmProviderPreset::Custom => aecr_key,
        }
        .map(RedactedSecret::new);
        let api_key_from_env = api_key.is_some();
        let model = aecr_model.unwrap_or_else(|| preset.default_model().to_owned());

        Self {
            preset,
            base_url,
            api_key,
            model,
            max_tool_rounds: DEFAULT_MAX_TOOL_ROUNDS,
            temperature: DEFAULT_TEMPERATURE,
            context_limit_tokens: preset.default_context_limit_tokens(),
            allow_camera_control,
            api_key_from_env,
        }
    }

    /// Returns the trimmed bearer API key slice if configured and non-empty.
    pub(crate) fn bearer_token(&self) -> Option<&str> {
        self.api_key
            .as_ref()
            .map(|secret| secret.expose().trim())
            .filter(|s| !s.is_empty())
    }

    /// Returns the default on-disk config path (`~/.config/aecr/assistant.json`).
    pub fn default_config_path() -> Result<PathBuf, AecrAxpError> {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .ok_or_else(|| {
                AecrAxpError::Filesystem(
                    "could not resolve user home directory from HOME or USERPROFILE".to_owned(),
                )
            })?;
        Ok(PathBuf::from(home)
            .join(".config")
            .join("aecr")
            .join("assistant.json"))
    }

    /// Loads an [`LlmConfig`] JSON file from `path`.
    pub fn load_from_disk(path: impl AsRef<Path>) -> Result<Self, AecrAxpError> {
        let path = path.as_ref();
        let raw = std::fs::read_to_string(path).map_err(|err| {
            AecrAxpError::Filesystem(format!("failed to read `{}`: {err}", path.display()))
        })?;
        serde_json::from_str(&raw).map_err(|err| {
            AecrAxpError::Filesystem(format!(
                "failed to parse LLM config `{}`: {err}",
                path.display()
            ))
        })
    }

    /// Atomically saves this [`LlmConfig`] as formatted JSON to `path` with `0600` Unix permissions.
    ///
    /// Environment-sourced API keys (`api_key_from_env == true`) are stripped before
    /// serialization and are never written to disk.
    pub fn save_to_disk(&self, path: impl AsRef<Path>) -> Result<(), AecrAxpError> {
        let to_save = if self.api_key_from_env && self.api_key.is_some() {
            let mut stripped = self.clone();
            stripped.api_key = None;
            std::borrow::Cow::Owned(stripped)
        } else {
            std::borrow::Cow::Borrowed(self)
        };
        let encoded = serde_json::to_string_pretty(to_save.as_ref()).map_err(|err| {
            AecrAxpError::Filesystem(format!("failed to serialize LLM config: {err}"))
        })?;
        write_private_file_atomic(path.as_ref(), encoded.as_bytes())
    }
}

/// Real-time progress events emitted during an AI Assistant turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AssistantStreamEvent {
    /// Concise plain-language current-step status update for the live UI ticker.
    StatusUpdate {
        /// Human-readable status label (e.g. `"Thinking..."`, `"Modeling BIM elements..."`).
        label: String,
    },
    /// Incremental assistant text token delta emitted during SSE streaming.
    TokenDelta {
        /// UTF-8 reply text fragment.
        delta: String,
    },
    /// A tool or meta-tool invocation has started.
    ToolStarted {
        /// Tool label being invoked (e.g. `"read_state"` or `"aec.place_family"`).
        tool: String,
        /// Compact preview of the tool arguments.
        detail: String,
    },
    /// A tool or meta-tool invocation has finished.
    ToolFinished {
        /// Tool label that completed.
        tool: String,
        /// Whether the tool completed without returning an error payload.
        ok: bool,
        /// Wall-clock execution duration in milliseconds.
        elapsed_ms: u64,
        /// Compact summary of the tool result.
        summary: String,
    },
    /// A delegated specialist worker has started executing a focused sub-task.
    WorkerStarted {
        /// Worker scope identifier (`"modeler"`, `"analyst_and_coordination"`, or `"cost_and_schedule"`).
        worker: String,
        /// Self-contained task assigned to the worker.
        task: String,
    },
    /// A delegated specialist worker has finished executing.
    WorkerFinished {
        /// Worker scope identifier.
        worker: String,
        /// Whether the worker completed without error.
        ok: bool,
        /// Compact summary of the worker's result.
        summary: String,
    },
    /// Context history was compacted into narrative memory.
    ContextCompacted {
        /// Estimated token count before compaction.
        before_tokens: usize,
        /// Estimated token count after compaction.
        after_tokens: usize,
        /// Number of older turns folded into narrative memory.
        turns_folded: usize,
    },
    /// The AI Assistant produced a final text reply.
    AssistantReply {
        /// Final assistant reply text.
        reply: String,
        /// Number of LLM completion rounds executed (1-based).
        rounds: usize,
    },
    /// An error occurred during the AI Assistant turn.
    Error(String),
    /// The AI Assistant turn was cooperatively cancelled via the cancel flag.
    Cancelled,
}

/// Result of probing an OpenAI-compatible BYOK LLM endpoint via [`test_connection`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionTestResult {
    /// Whether the endpoint is reachable and accepted the configured credentials.
    pub ok: bool,
    /// HTTP status code returned by the decisive probe request.
    pub status_code: u16,
    /// Total probe latency in milliseconds.
    pub latency_ms: u64,
    /// Human-readable status or diagnostic message.
    pub message: String,
    /// Number of models reported by `/models` or `/api/tags`, if available.
    pub models_found: usize,
}

fn count_models_in_payload(raw_body: &str) -> usize {
    let Ok(val) = serde_json::from_str::<Value>(raw_body) else {
        return 0;
    };
    if let Some(arr) = val.get("data").and_then(Value::as_array) {
        arr.len()
    } else if let Some(arr) = val.get("models").and_then(Value::as_array) {
        arr.len()
    } else {
        0
    }
}

fn auth_failure_message(status_code: u16) -> String {
    if status_code == 401 {
        "401 Unauthorized — check API key".to_owned()
    } else {
        format!("{status_code} Forbidden — check API key")
    }
}

/// Probes connectivity and authentication for `config` with a 15-second timeout and redirects disabled.
///
/// Validates `config.base_url` first, sends `GET {base_url}/models`, falls back to
/// `GET {origin}/api/tags` on HTTP 404 for loopback or Ollama endpoints, and on remote
/// hosts follows a `200 OK` from `/models` with a minimal `max_tokens: 1`
/// `POST {base_url}/chat/completions` probe to verify authentication.
pub async fn test_connection(config: &LlmConfig) -> Result<ConnectionTestResult, AecrAxpError> {
    let base_url = validate_base_url(&config.base_url)?;
    let is_loopback = base_url.host_str().is_some_and(is_loopback_endpoint_host);

    let client = build_http_client(HTTP_PROBE_TIMEOUT)?;
    let auth_key = config.bearer_token();
    let started = Instant::now();

    let models_url = join_endpoint(&base_url, "models");
    let mut models_req = client.get(&models_url);
    if let Some(key) = auth_key {
        models_req = models_req.bearer_auth(key);
    }
    let models_resp = models_req
        .send()
        .await
        .map_err(|err| AecrAxpError::Llm(format!("connection test request failed: {err}")))?;
    let status = models_resp.status();
    let raw_body = read_bounded_body(models_resp, MAX_LLM_RESPONSE_BYTES).await?;

    let elapsed_ms =
        |start: Instant| u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);

    if status.as_u16() == 401 || status.as_u16() == 403 {
        return Ok(ConnectionTestResult {
            ok: false,
            status_code: status.as_u16(),
            latency_ms: elapsed_ms(started),
            message: auth_failure_message(status.as_u16()),
            models_found: 0,
        });
    }

    if status.as_u16() == 404 && (is_loopback || config.preset == LlmProviderPreset::OllamaLocal) {
        let origin = base_url.origin().ascii_serialization();
        let tags_url = format!("{}/api/tags", origin.trim_end_matches('/'));
        let mut tags_req = client.get(&tags_url);
        if let Some(key) = auth_key {
            tags_req = tags_req.bearer_auth(key);
        }
        let tags_resp = tags_req
            .send()
            .await
            .map_err(|err| AecrAxpError::Llm(format!("Ollama /api/tags probe failed: {err}")))?;
        let tags_status = tags_resp.status();
        let tags_body = read_bounded_body(tags_resp, MAX_LLM_RESPONSE_BYTES).await?;
        let latency_ms = elapsed_ms(started);

        if tags_status.is_success() {
            let models_found = count_models_in_payload(&tags_body);
            return Ok(ConnectionTestResult {
                ok: true,
                status_code: tags_status.as_u16(),
                latency_ms,
                message: format!("Connected via /api/tags ({models_found} models)"),
                models_found,
            });
        }

        let msg = if tags_status.as_u16() == 401 || tags_status.as_u16() == 403 {
            auth_failure_message(tags_status.as_u16())
        } else {
            format!("HTTP {} from /api/tags", tags_status.as_u16())
        };
        return Ok(ConnectionTestResult {
            ok: false,
            status_code: tags_status.as_u16(),
            latency_ms,
            message: msg,
            models_found: 0,
        });
    }

    if !status.is_success() {
        return Ok(ConnectionTestResult {
            ok: false,
            status_code: status.as_u16(),
            latency_ms: elapsed_ms(started),
            message: format!("HTTP {} from /models", status.as_u16()),
            models_found: 0,
        });
    }

    let models_found = count_models_in_payload(&raw_body);

    if !is_loopback {
        let chat_url = join_endpoint(&base_url, "chat/completions");
        let ping_body = json!({
            "model": config.model,
            "messages": [{ "role": "user", "content": "ping" }],
            "max_tokens": 1,
        });
        let mut chat_req = client.post(&chat_url).json(&ping_body);
        if let Some(key) = auth_key {
            chat_req = chat_req.bearer_auth(key);
        }
        let chat_resp = chat_req
            .send()
            .await
            .map_err(|err| AecrAxpError::Llm(format!("auth probe request failed: {err}")))?;
        let chat_status = chat_resp.status();
        let _chat_body = read_bounded_body(chat_resp, MAX_LLM_RESPONSE_BYTES).await?;
        let latency_ms = elapsed_ms(started);

        if chat_status.as_u16() == 401 || chat_status.as_u16() == 403 {
            return Ok(ConnectionTestResult {
                ok: false,
                status_code: chat_status.as_u16(),
                latency_ms,
                message: auth_failure_message(chat_status.as_u16()),
                models_found,
            });
        }
        if !chat_status.is_success() {
            return Ok(ConnectionTestResult {
                ok: false,
                status_code: chat_status.as_u16(),
                latency_ms,
                message: format!("HTTP {} from /chat/completions", chat_status.as_u16()),
                models_found,
            });
        }
    }

    Ok(ConnectionTestResult {
        ok: true,
        status_code: status.as_u16(),
        latency_ms: elapsed_ms(started),
        message: format!("Connected ({models_found} models)"),
        models_found,
    })
}

/// A single prior chat turn passed into [`send_chat_completion`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatTurn {
    /// OpenAI chat message role (`"user"`, `"assistant"`, or `"system"`).
    pub role: String,
    /// Message text content.
    pub content: String,
}

/// Token usage telemetry reported by an OpenAI-compatible `/chat/completions` endpoint.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmUsage {
    /// Number of tokens in the prompt / input context.
    #[serde(default)]
    pub prompt_tokens: usize,
    /// Number of tokens generated in the completion.
    #[serde(default)]
    pub completion_tokens: usize,
    /// Total tokens billed for the request.
    #[serde(default)]
    pub total_tokens: usize,
}

/// Final response returned by [`send_chat_completion`] and [`crate::AssistantHarness::chat_turn`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmChatResponse {
    /// Final assistant reply text after tool execution completes.
    pub reply: String,
    /// Ordered list of tool invocations executed during the turn.
    pub tool_calls_made: Vec<String>,
    /// Authoritative BIM document revision on the session engine after the turn.
    pub revision: u64,
    /// Token usage telemetry reported by the LLM endpoint, if provided.
    #[serde(default)]
    pub usage: Option<LlmUsage>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ChatCompletionsResponse {
    pub(crate) choices: Vec<ChatChoice>,
    #[serde(default)]
    pub(crate) usage: Option<LlmUsage>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ChatChoice {
    pub(crate) message: AssistantMessage,
}

#[derive(Debug, Deserialize)]
pub(crate) struct AssistantMessage {
    #[serde(default)]
    pub(crate) content: Option<String>,
    #[serde(default)]
    pub(crate) tool_calls: Option<Vec<IncomingToolCall>>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct IncomingToolCall {
    #[serde(default)]
    pub(crate) id: Option<String>,
    #[serde(rename = "type", default = "default_function_type")]
    pub(crate) kind: String,
    pub(crate) function: IncomingFunctionCall,
}

#[derive(Debug, Deserialize)]
pub(crate) struct IncomingFunctionCall {
    pub(crate) name: String,
    pub(crate) arguments: Value,
}

fn format_arguments_string(raw: &Value) -> String {
    match raw {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

pub(crate) fn preview_arguments(raw: &Value, max_chars: usize) -> String {
    match raw {
        Value::String(text) => truncate_preview(text, max_chars),
        other => truncate_preview(&other.to_string(), max_chars),
    }
}

pub(crate) fn normalize_assistant_tool_calls(
    content: Option<String>,
    incoming_calls: Vec<IncomingToolCall>,
    round: usize,
) -> (Vec<(String, IncomingToolCall)>, Value) {
    let normalized_calls: Vec<(String, IncomingToolCall)> = incoming_calls
        .into_iter()
        .enumerate()
        .map(|(idx, call)| {
            let call_id = resolve_tool_call_id(call.id.as_deref(), round, idx);
            (call_id, call)
        })
        .collect();
    let assistant_tool_calls: Vec<Value> = normalized_calls
        .iter()
        .map(|(call_id, call)| {
            json!({
                "id": call_id,
                "type": call.kind,
                "function": {
                    "name": call.function.name,
                    "arguments": format_arguments_string(&call.function.arguments),
                }
            })
        })
        .collect();
    let assistant_msg = json!({
        "role": "assistant",
        "content": content,
        "tool_calls": assistant_tool_calls,
    });
    (normalized_calls, assistant_msg)
}

fn resolve_tool_call_id(raw_id: Option<&str>, round: usize, idx: usize) -> String {
    match raw_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => id.to_owned(),
        None => format!("call_{round}_{idx}"),
    }
}

pub(crate) fn emit_stream_event(
    tx: Option<&UnboundedSender<AssistantStreamEvent>>,
    event: AssistantStreamEvent,
) {
    if let Some(sender) = tx {
        let _ = sender.send(event);
    }
}

/// Maps a streaming OpenAI tool name to a concise plain-language status label.
pub(crate) fn streaming_tool_status_label(tool_name: &str) -> &'static str {
    match tool_name.trim() {
        "aec_place_family"
        | "aec.place_family"
        | "aec_batch_mutate"
        | "aec.batch_mutate"
        | "aec_propose_add_wall"
        | "aec.propose_add_wall"
        | "aec_propose_resize_member"
        | "aec.propose_resize_member"
        | "aec_propose_add_beam"
        | "aec.propose_add_beam"
        | "aec_undo"
        | "aec.undo"
        | "aec_redo"
        | "aec.redo" => "Modeling BIM elements...",
        "aec_audit_model"
        | "aec.audit_model"
        | "aec_list_clashes"
        | "aec.list_clashes"
        | "aec_get_failing_verifications"
        | "aec.get_failing_verifications" => "Auditing coordination and code checks...",
        "aec_get_cost_summary"
        | "aec.get_cost_summary"
        | "aec_export_boq_csv"
        | "aec.export_boq_csv"
        | "aec_get_timeliner_status"
        | "aec.get_timeliner_status" => "Checking 4D schedule and 5D cost...",
        "aec_get_thermal_summary" | "aec.get_thermal_summary" => {
            "Evaluating thermal performance..."
        }
        "aec_analyze_sewerage" | "aec.analyze_sewerage" => "Analyzing civil sewerage...",
        "aec_render_plan_view"
        | "aec.render_plan_view"
        | "aec_render_still"
        | "aec.render_still" => "Rendering architectural preview...",
        "aec_set_camera" | "aec.set_camera" => "Adjusting viewport camera...",
        "delegate_worker" => "Delegating BIM specialist task...",
        _ => "Preparing action...",
    }
}

fn emit_status_if_changed(
    tx: Option<&UnboundedSender<AssistantStreamEvent>>,
    last_status: &mut Option<&'static str>,
    label: &'static str,
) {
    if *last_status != Some(label) {
        *last_status = Some(label);
        emit_stream_event(
            tx,
            AssistantStreamEvent::StatusUpdate {
                label: label.to_owned(),
            },
        );
    }
}

async fn await_with_cancel<F, T>(cancel: &AtomicBool, fut: F) -> Result<T, AecrAxpError>
where
    F: Future<Output = Result<T, AecrAxpError>>,
{
    if cancel.load(Ordering::Acquire) {
        return Err(AecrAxpError::Cancelled);
    }
    let mut pinned_fut = std::pin::pin!(fut);
    loop {
        let sleep_fut = std::pin::pin!(tokio::time::sleep(Duration::from_millis(25)));
        match futures_util::future::select(pinned_fut.as_mut(), sleep_fut).await {
            futures_util::future::Either::Left((res, _)) => return res,
            futures_util::future::Either::Right(((), _)) => {
                if cancel.load(Ordering::Acquire) {
                    return Err(AecrAxpError::Cancelled);
                }
            }
        }
    }
}

#[derive(Debug, Default)]
struct SseToolCallAcc {
    id: Option<String>,
    kind: String,
    name: String,
    arguments: String,
}

#[allow(clippy::too_many_arguments)]
fn process_sse_line(
    line: &str,
    content_acc: &mut String,
    has_content: &mut bool,
    tool_calls: &mut BTreeMap<usize, SseToolCallAcc>,
    usage: &mut Option<LlmUsage>,
    last_status: &mut Option<&'static str>,
    emit_token_deltas: bool,
    tx: Option<&UnboundedSender<AssistantStreamEvent>>,
) -> Result<bool, AecrAxpError> {
    let trimmed = line.trim_end_matches('\r').trim();
    if trimmed.is_empty() || trimmed.starts_with(':') {
        return Ok(false);
    }
    let Some(raw_data) = trimmed.strip_prefix("data:") else {
        return Ok(false);
    };
    let data = raw_data.trim();
    if data.is_empty() {
        return Ok(false);
    }
    if data == "[DONE]" {
        return Ok(true);
    }
    let Ok(val) = serde_json::from_str::<Value>(data) else {
        return Ok(false);
    };
    if let Some(err_val) = val.get("error").filter(|v| !v.is_null()) {
        let detail = err_val
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| err_val.to_string());
        return Err(AecrAxpError::Llm(format!(
            "LLM SSE stream error: {}",
            truncate_preview(&detail, 512)
        )));
    }
    if let Some(usage_val) = val.get("usage").filter(|v| v.is_object())
        && let Ok(parsed_usage) = LlmUsage::deserialize(usage_val)
    {
        *usage = Some(parsed_usage);
    }
    let Some(delta) = val
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|c| c.get("delta"))
    else {
        return Ok(false);
    };

    let has_reasoning = delta
        .get("reasoning_content")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
        || delta
            .get("reasoning")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty());
    if has_reasoning {
        emit_status_if_changed(tx, last_status, "Reasoning through BIM design...");
    }

    if let Some(tc_arr) = delta.get("tool_calls").and_then(Value::as_array) {
        for item in tc_arr {
            let idx = item
                .get("index")
                .and_then(Value::as_u64)
                .and_then(|v| usize::try_from(v).ok())
                .unwrap_or_else(|| {
                    tool_calls
                        .keys()
                        .next_back()
                        .map_or(0, |last| last.saturating_add(1))
                });
            let entry = tool_calls.entry(idx).or_insert_with(|| SseToolCallAcc {
                id: None,
                kind: default_function_type(),
                name: String::new(),
                arguments: String::new(),
            });
            if let Some(id) = item.get("id").and_then(Value::as_str)
                && !id.is_empty()
            {
                entry.id = Some(id.to_owned());
            }
            if let Some(kind) = item.get("type").and_then(Value::as_str)
                && !kind.is_empty()
            {
                entry.kind = kind.to_owned();
            }
            if let Some(func) = item.get("function") {
                if let Some(name_part) = func.get("name").and_then(Value::as_str)
                    && !name_part.is_empty()
                {
                    entry.name.push_str(name_part);
                    let status_label = streaming_tool_status_label(&entry.name);
                    emit_status_if_changed(tx, last_status, status_label);
                }
                if let Some(args_part) = func.get("arguments").and_then(Value::as_str) {
                    entry.arguments.push_str(args_part);
                }
            }
        }
    }

    if let Some(content_part) = delta.get("content").and_then(Value::as_str)
        && !content_part.is_empty()
    {
        *has_content = true;
        content_acc.push_str(content_part);
        if tool_calls.is_empty() {
            emit_status_if_changed(tx, last_status, "Writing reply...");
            if emit_token_deltas {
                emit_stream_event(
                    tx,
                    AssistantStreamEvent::TokenDelta {
                        delta: content_part.to_owned(),
                    },
                );
            }
        }
    }

    Ok(false)
}

async fn read_sse_chat_completion(
    mut resp: reqwest::Response,
    max_bytes: usize,
    cancel: &AtomicBool,
    emit_token_deltas: bool,
    tx: Option<&UnboundedSender<AssistantStreamEvent>>,
) -> Result<ChatCompletionsResponse, AecrAxpError> {
    let mut total_bytes: usize = 0;
    let mut line_buf: Vec<u8> = Vec::new();
    let mut content_acc = String::new();
    let mut has_content = false;
    let mut tool_calls: BTreeMap<usize, SseToolCallAcc> = BTreeMap::new();
    let mut usage: Option<LlmUsage> = None;
    let mut last_status: Option<&'static str> = None;
    let mut done = false;

    while !done {
        if cancel.load(Ordering::Acquire) {
            return Err(AecrAxpError::Cancelled);
        }
        let next_chunk = await_with_cancel(cancel, async {
            resp.chunk()
                .await
                .map_err(|err| AecrAxpError::Llm(format!("failed to read SSE stream: {err}")))
        })
        .await?;
        let Some(chunk) = next_chunk else {
            break;
        };
        if cancel.load(Ordering::Acquire) {
            return Err(AecrAxpError::Cancelled);
        }
        total_bytes = total_bytes.saturating_add(chunk.len());
        if total_bytes > max_bytes {
            return Err(AecrAxpError::Llm(format!(
                "HTTP response body exceeds {max_bytes} byte limit"
            )));
        }

        let mut start = 0;
        for (idx, &byte) in chunk.iter().enumerate() {
            if byte == b'\n' {
                line_buf.extend_from_slice(&chunk[start..idx]);
                start = idx + 1;
                let line = String::from_utf8_lossy(&line_buf);
                let finished = process_sse_line(
                    &line,
                    &mut content_acc,
                    &mut has_content,
                    &mut tool_calls,
                    &mut usage,
                    &mut last_status,
                    emit_token_deltas,
                    tx,
                )?;
                line_buf.clear();
                if finished {
                    done = true;
                    break;
                }
            }
        }
        if !done && start < chunk.len() {
            line_buf.extend_from_slice(&chunk[start..]);
        }
    }

    if !done && !line_buf.is_empty() {
        let line = String::from_utf8_lossy(&line_buf);
        if process_sse_line(
            &line,
            &mut content_acc,
            &mut has_content,
            &mut tool_calls,
            &mut usage,
            &mut last_status,
            emit_token_deltas,
            tx,
        )? {
            done = true;
        }
    }

    if !done && !has_content && tool_calls.is_empty() {
        return Err(AecrAxpError::Llm(
            "SSE stream ended prematurely before [DONE] with no content or tool calls".to_owned(),
        ));
    }

    let assembled_calls = if tool_calls.is_empty() {
        None
    } else {
        Some(
            tool_calls
                .into_values()
                .map(|acc| IncomingToolCall {
                    id: acc.id,
                    kind: if acc.kind.is_empty() {
                        default_function_type()
                    } else {
                        acc.kind
                    },
                    function: IncomingFunctionCall {
                        name: acc.name,
                        arguments: Value::String(acc.arguments),
                    },
                })
                .collect(),
        )
    };

    Ok(ChatCompletionsResponse {
        choices: vec![ChatChoice {
            message: AssistantMessage {
                content: if has_content { Some(content_acc) } else { None },
                tool_calls: assembled_calls,
            },
        }],
        usage,
    })
}

fn forward_or_emit_error<T>(
    tx: Option<&UnboundedSender<AssistantStreamEvent>>,
    res: Result<T, AecrAxpError>,
) -> Result<T, AecrAxpError> {
    if let Err(ref err) = res
        && !matches!(err, AecrAxpError::Cancelled)
    {
        emit_stream_event(tx, AssistantStreamEvent::Error(err.to_string()));
    }
    res
}

/// Sends a single `/chat/completions` HTTP round, requesting SSE (`stream: true`) when `tx.is_some()`
/// and falling back cleanly when the endpoint responds with `application/json`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn send_chat_completion_round(
    client: &reqwest::Client,
    endpoint: &str,
    auth_key: Option<&str>,
    config: &LlmConfig,
    messages: &[Value],
    tools: &[Value],
    cancel: &AtomicBool,
    emit_token_deltas: bool,
    tx: Option<&UnboundedSender<AssistantStreamEvent>>,
) -> Result<ChatCompletionsResponse, AecrAxpError> {
    if cancel.load(Ordering::Acquire) {
        return Err(AecrAxpError::Cancelled);
    }

    let mut body = json!({
        "model": config.model,
        "temperature": config.temperature,
        "messages": messages,
    });
    if let Some(obj) = body.as_object_mut() {
        if !tools.is_empty() {
            obj.insert("tools".to_owned(), Value::Array(tools.to_vec()));
        }
        if tx.is_some() {
            obj.insert("stream".to_owned(), Value::Bool(true));
            obj.insert(
                "stream_options".to_owned(),
                json!({ "include_usage": true }),
            );
        }
    }

    let mut req = client.post(endpoint).json(&body);
    if let Some(key) = auth_key {
        req = req.bearer_auth(key);
    }

    let resp = forward_or_emit_error(
        tx,
        await_with_cancel(cancel, async {
            req.send()
                .await
                .map_err(|err| AecrAxpError::Llm(format!("HTTP request failed: {err}")))
        })
        .await,
    )?;

    let status = resp.status();
    if !status.is_success() {
        let raw_text = forward_or_emit_error(
            tx,
            await_with_cancel(cancel, read_bounded_body(resp, MAX_LLM_RESPONSE_BYTES)).await,
        )?;
        let err = AecrAxpError::Llm(format!(
            "LLM endpoint `{endpoint}` returned HTTP {status}: {}",
            truncate_preview(&raw_text, 512)
        ));
        emit_stream_event(tx, AssistantStreamEvent::Error(err.to_string()));
        return Err(err);
    }

    let is_sse = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"));

    if is_sse {
        forward_or_emit_error(
            tx,
            read_sse_chat_completion(resp, MAX_LLM_RESPONSE_BYTES, cancel, emit_token_deltas, tx)
                .await,
        )
    } else {
        let raw_text = forward_or_emit_error(
            tx,
            await_with_cancel(cancel, read_bounded_body(resp, MAX_LLM_RESPONSE_BYTES)).await,
        )?;
        if cancel.load(Ordering::Acquire) {
            return Err(AecrAxpError::Cancelled);
        }
        serde_json::from_str::<ChatCompletionsResponse>(&raw_text).map_err(|err| {
            let axp_err = AecrAxpError::Llm(format!("invalid chat completion JSON: {err}"));
            emit_stream_event(tx, AssistantStreamEvent::Error(axp_err.to_string()));
            axp_err
        })
    }
}

pub(crate) fn truncate_preview(text: &str, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => format!("{}…", &text[..byte_idx]),
        None => text.to_owned(),
    }
}

fn preview_tool_label(tool_name: &str, raw_args: &Value) -> String {
    if tool_name == "run_tool" {
        if let Some(cap_name) = raw_args.get("name").and_then(Value::as_str) {
            return format!("run_tool:{cap_name}");
        }
        if let Value::String(text) = raw_args
            && let Ok(parsed) = serde_json::from_str::<Value>(text.trim())
            && let Some(cap_name) = parsed.get("name").and_then(Value::as_str)
        {
            return format!("run_tool:{cap_name}");
        }
    }
    tool_name.to_owned()
}

fn default_function_type() -> String {
    "function".to_owned()
}

/// Returns the strictly bounded 5 AXP meta-tool definitions in OpenAI function-calling schema.
///
/// `approve_job` is intentionally omitted so an LLM cannot self-approve destructive
/// operations such as `aec.stage_spatial_diff_commit`.
#[must_use]
pub fn axp_meta_tools_schema() -> Vec<Value> {
    vec![
        json!({
            "type": "function",
            "function": {
                "name": "find_tools",
                "description": "Discover session-visible AECR AXP capabilities by namespace and keyword.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "namespace": { "type": "string", "description": "Optional namespace prefix such as 'aec'." },
                        "query": { "type": "string", "description": "Optional keyword filter." },
                        "limit": { "type": "integer", "minimum": 1, "description": "Maximum number of entries to return." }
                    }
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "inspect_tools",
                "description": "Fetch full signatures, JSON Schemas, and annotations for named capabilities.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "names": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Capability names to inspect."
                        }
                    },
                    "required": ["names"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "read_state",
                "description": "Read one or more live HostStateStore snapshots by URI.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "uris": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "State URIs such as 'state://project/summary'."
                        }
                    },
                    "required": ["uris"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "run_tool",
                "description": "Invoke a named AECR AXP capability with optional dry_run preview and optimistic revision guard.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "name": { "type": "string", "description": "Registered capability name, e.g. 'aec.audit_model'." },
                        "params": { "type": "object", "description": "Capability input parameters." },
                        "dry_run": { "type": "boolean", "description": "Preview diff without mutating document revision." },
                        "expected_revision": { "type": "string", "description": "Optional optimistic revision tag such as 'rev-0-d0'." },
                        "wait_ms": { "type": "integer", "minimum": 0, "description": "Bounded synchronous wait time in milliseconds." }
                    },
                    "required": ["name"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "read_artifact",
                "description": "Read a content-addressed binary artifact or byte range from the runtime ArtifactStore.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "artifact_id": { "type": "string", "description": "Content-addressed hex artifact identifier." },
                        "start": { "type": "integer", "minimum": 0, "description": "Inclusive start byte offset." },
                        "end_exclusive": { "type": "integer", "minimum": 0, "description": "Exclusive end byte offset." }
                    },
                    "required": ["artifact_id"]
                }
            }
        }),
    ]
}

pub(crate) fn parse_tool_arguments(raw: &Value) -> Result<Value, AecrAxpError> {
    match raw {
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                Ok(json!({}))
            } else {
                serde_json::from_str(trimmed).map_err(|err| {
                    AecrAxpError::InvalidInput(format!("invalid JSON tool arguments: {err}"))
                })
            }
        }
        Value::Null => Ok(json!({})),
        other => Ok(other.clone()),
    }
}

fn extract_string_vec(args: &Value, field: &str) -> Result<Vec<String>, AecrAxpError> {
    let arr = args
        .get(field)
        .and_then(Value::as_array)
        .ok_or_else(|| AecrAxpError::InvalidInput(format!("missing array field `{field}`")))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str().ok_or_else(|| {
            AecrAxpError::InvalidInput(format!("non-string element in `{field}`"))
        })?;
        out.push(s.to_owned());
    }
    Ok(out)
}

/// Runs an OpenAI-compatible `/chat/completions` meta-tool agent loop against `host`
/// with cooperative cancellation and optional [`AssistantStreamEvent`] streaming.
///
/// Validates `config.base_url` through the SSRF guard, enforces redirect-free bounded HTTP
/// responses, dispatches the 5 AXP meta-tools in-process (`find_tools`, `inspect_tools`,
/// `read_state`, `run_tool`, `read_artifact`), and stops cleanly when `cancel` is set.
pub async fn send_chat_completion(
    host: &AecAxpHost,
    session_id: &SessionId,
    config: &LlmConfig,
    history: &[ChatTurn],
    user_prompt: &str,
    cancel: &AtomicBool,
    tx: Option<&UnboundedSender<AssistantStreamEvent>>,
) -> Result<LlmChatResponse, AecrAxpError> {
    let base_url = match validate_base_url(&config.base_url) {
        Ok(url) => url,
        Err(err) => {
            emit_stream_event(tx, AssistantStreamEvent::Error(err.to_string()));
            return Err(err);
        }
    };
    let client = match build_http_client(HTTP_CHAT_TIMEOUT) {
        Ok(c) => c,
        Err(err) => {
            emit_stream_event(tx, AssistantStreamEvent::Error(err.to_string()));
            return Err(err);
        }
    };

    let endpoint = join_endpoint(&base_url, "chat/completions");
    let tools = axp_meta_tools_schema();

    let mut messages = Vec::with_capacity(history.len() + 2);
    messages.push(json!({
        "role": "system",
        "content": META_TOOL_SYSTEM_PROMPT,
    }));
    for turn in history {
        messages.push(json!({
            "role": turn.role,
            "content": turn.content,
        }));
    }
    messages.push(json!({
        "role": "user",
        "content": user_prompt,
    }));

    let mut tool_calls_made = Vec::new();
    let mut last_usage: Option<LlmUsage> = None;
    let auth_key = config.bearer_token();

    for round in 0..=config.max_tool_rounds {
        if cancel.load(Ordering::Acquire) {
            emit_stream_event(tx, AssistantStreamEvent::Cancelled);
            return Err(AecrAxpError::Cancelled);
        }

        let parsed = match send_chat_completion_round(
            &client, &endpoint, auth_key, config, &messages, &tools, cancel, true, tx,
        )
        .await
        {
            Ok(p) => p,
            Err(AecrAxpError::Cancelled) => {
                emit_stream_event(tx, AssistantStreamEvent::Cancelled);
                return Err(AecrAxpError::Cancelled);
            }
            Err(err) => return Err(err),
        };

        if parsed.usage.is_some() {
            last_usage = parsed.usage;
        }

        let Some(choice) = parsed.choices.into_iter().next() else {
            let err = AecrAxpError::Llm("LLM response contained no choices".to_owned());
            emit_stream_event(tx, AssistantStreamEvent::Error(err.to_string()));
            return Err(err);
        };

        let incoming_calls = choice.message.tool_calls.unwrap_or_default();
        if incoming_calls.is_empty() {
            let reply = choice.message.content.unwrap_or_default();
            let revision = host.engine().revision();
            emit_stream_event(
                tx,
                AssistantStreamEvent::AssistantReply {
                    reply: reply.clone(),
                    rounds: round + 1,
                },
            );
            return Ok(LlmChatResponse {
                reply,
                tool_calls_made,
                revision,
                usage: last_usage,
            });
        }

        if round == config.max_tool_rounds {
            let err = AecrAxpError::Llm(format!(
                "exceeded max_tool_rounds ({})",
                config.max_tool_rounds
            ));
            emit_stream_event(tx, AssistantStreamEvent::Error(err.to_string()));
            return Err(err);
        }

        let (normalized_calls, assistant_msg) =
            normalize_assistant_tool_calls(choice.message.content, incoming_calls, round);
        messages.push(assistant_msg);

        for (call_id, call) in normalized_calls {
            if cancel.load(Ordering::Acquire) {
                emit_stream_event(tx, AssistantStreamEvent::Cancelled);
                return Err(AecrAxpError::Cancelled);
            }

            let start_label = preview_tool_label(&call.function.name, &call.function.arguments);
            let detail = preview_arguments(&call.function.arguments, MAX_STREAM_PREVIEW_CHARS);
            emit_stream_event(
                tx,
                AssistantStreamEvent::ToolStarted {
                    tool: start_label,
                    detail,
                },
            );

            let started = Instant::now();
            let (label, ok, output) = dispatch_meta_tool(
                host,
                session_id,
                config,
                &call.function.name,
                &call.function.arguments,
            )
            .await;
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

            emit_stream_event(
                tx,
                AssistantStreamEvent::ToolFinished {
                    tool: label.clone(),
                    ok,
                    elapsed_ms,
                    summary: truncate_preview(&output, MAX_STREAM_PREVIEW_CHARS),
                },
            );

            tool_calls_made.push(label);
            messages.push(json!({
                "role": "tool",
                "tool_call_id": call_id,
                "content": output,
            }));
        }
    }

    let err = AecrAxpError::Llm(format!(
        "exceeded max_tool_rounds ({})",
        config.max_tool_rounds
    ));
    emit_stream_event(tx, AssistantStreamEvent::Error(err.to_string()));
    Err(err)
}

async fn dispatch_meta_tool(
    host: &AecAxpHost,
    session_id: &SessionId,
    config: &LlmConfig,
    tool_name: &str,
    raw_args: &Value,
) -> (String, bool, String) {
    let args = match parse_tool_arguments(raw_args) {
        Ok(v) => v,
        Err(err) => {
            return (
                tool_name.to_owned(),
                false,
                json!({ "error": err.to_string() }).to_string(),
            );
        }
    };

    let mut label = tool_name.to_owned();
    let result: Result<String, AecrAxpError> = match tool_name {
        "find_tools" => {
            let query = args.get("query").and_then(Value::as_str);
            let namespace = args.get("namespace").and_then(Value::as_str);
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .and_then(|v| usize::try_from(v).ok());
            host.find_tools(session_id, query, namespace, limit)
                .and_then(|resp| {
                    serde_json::to_string(&resp).map_err(|err| AecrAxpError::Llm(err.to_string()))
                })
        }
        "inspect_tools" => extract_string_vec(&args, "names").and_then(|names| {
            host.inspect_tools(session_id, &names).and_then(|resp| {
                serde_json::to_string(&resp).map_err(|err| AecrAxpError::Llm(err.to_string()))
            })
        }),
        "read_state" => extract_string_vec(&args, "uris").and_then(|uris| {
            host.read_state(session_id, &uris).and_then(|resp| {
                serde_json::to_string(&resp).map_err(|err| AecrAxpError::Llm(err.to_string()))
            })
        }),
        "run_tool" => match args.get("name").and_then(Value::as_str) {
            Some(cap_name) => {
                label = format!("run_tool:{cap_name}");
                let params = args.get("params").cloned().unwrap_or_else(|| json!({}));
                let dry_run = args
                    .get("dry_run")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if cap_name == APPROVAL_GATED_COMMIT_CAPABILITY && !dry_run {
                    Err(AecrAxpError::InvalidInput(
                        "autonomous spatial diff commit requires explicit human approval; set dry_run=true to preview"
                            .to_owned(),
                    ))
                } else if cap_name == CAMERA_CONTROL_CAPABILITY && !config.allow_camera_control {
                    Err(AecrAxpError::InvalidInput(
                        "camera control is disabled by LlmConfig::allow_camera_control".to_owned(),
                    ))
                } else {
                    let expected_revision = args
                        .get("expected_revision")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    let wait_ms = args
                        .get("wait_ms")
                        .and_then(Value::as_u64)
                        .or(Some(DEFAULT_RUN_TOOL_WAIT_MS));
                    host.run_tool(
                        session_id,
                        cap_name,
                        params,
                        dry_run,
                        expected_revision,
                        wait_ms,
                    )
                    .await
                    .and_then(|resp| {
                        serde_json::to_string(&resp)
                            .map_err(|err| AecrAxpError::Llm(err.to_string()))
                    })
                }
            }
            None => Err(AecrAxpError::InvalidInput(
                "missing string field `name` for `run_tool`".to_owned(),
            )),
        },
        "read_artifact" => match args.get("artifact_id").and_then(Value::as_str) {
            Some(artifact_id) => {
                let start = args.get("start").and_then(Value::as_u64);
                let end_exclusive = args.get("end_exclusive").and_then(Value::as_u64);
                host.read_artifact(artifact_id, start, end_exclusive)
                    .and_then(|slice| {
                        serde_json::to_string(&slice)
                            .map_err(|err| AecrAxpError::Llm(err.to_string()))
                    })
            }
            None => Err(AecrAxpError::InvalidInput(
                "missing string field `artifact_id` for `read_artifact`".to_owned(),
            )),
        },
        unknown => Err(AecrAxpError::InvalidInput(format!(
            "unsupported meta-tool `{unknown}`"
        ))),
    };

    let (ok, content) = match result {
        Ok(encoded) => (true, encoded),
        Err(err) => (false, json!({ "error": err.to_string() }).to_string()),
    };
    (label, ok, content)
}

impl AecAxpHost {
    /// Runs an OpenAI-compatible BYOK LLM agent loop bound to the 5 AXP meta-tools.
    pub async fn chat_with_llm(
        &self,
        session_id: &SessionId,
        config: &LlmConfig,
        history: &[ChatTurn],
        user_message: &str,
    ) -> Result<LlmChatResponse, AecrAxpError> {
        let cancel = AtomicBool::new(false);
        send_chat_completion(
            self,
            session_id,
            config,
            history,
            user_message,
            &cancel,
            None,
        )
        .await
    }

    /// Runs an OpenAI-compatible BYOK LLM agent loop with cooperative cancellation
    /// and non-blocking [`AssistantStreamEvent`] progress reporting.
    pub async fn chat_with_llm_stream(
        &self,
        session_id: &SessionId,
        config: &LlmConfig,
        history: &[ChatTurn],
        user_prompt: &str,
        cancel: &AtomicBool,
        tx: Option<&UnboundedSender<AssistantStreamEvent>>,
    ) -> Result<LlmChatResponse, AecrAxpError> {
        send_chat_completion(self, session_id, config, history, user_prompt, cancel, tx).await
    }
}
