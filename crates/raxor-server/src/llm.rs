//! Direct LLM executor: standalone OpenAI-compatible HTTP servers
//! only (oMLX, MLX-LM, Ollama, LM Studio, OpenAI, generic) — see
//! docs/LLM-PROVIDERS.md. There is deliberately no embedded
//! GGUF/llama.cpp engine in RAXOR; local models run in their own
//! server process and RAXOR talks to `{base_url}/chat/completions`
//! and `{base_url}/models` like any other OpenAI-compatible client.
//!
//! Provenance: written for RAXOR. The endpoint-normalization idea
//! (accept a base URL with or without a trailing `/v1` or
//! `/chat/completions`) and `stream_options.include_usage` follow
//! the provider loop in RIGA `crates/riga-server/src/ws.rs`
//! (baseline `7f0bc6e`, MIT) read as a reference; no RIGA code is
//! copied and RIGA's tool loop / session ownership is not borrowed.
//! v1 is text-only: no tools/function calling, no embeddings. If a
//! provider returns `tool_calls` anyway, the run fails with an
//! explicit unsupported error instead of silently dropping them.
//!
//! API keys are never stored on a profile. `llm_api_key_secret_ref`
//! names a server environment variable (`env:NAME` or bare `NAME`)
//! resolved at call time; the resolved value is only placed in the
//! `Authorization` header and is never returned or logged. A ref
//! whose env var is unset is a hard error (never a silent
//! unauthenticated call); no ref means no auth header (the normal
//! local-server case).

use crate::auth::AuthIdentity;
use crate::routes::{bad, ApiResult};
use crate::AppState;
use axum::{
    extract::{Extension, State},
    response::IntoResponse,
    Json,
};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::time::Duration;
use tokio::sync::mpsc;

/// `executor_key` anchor recorded on LLM tasks/outputs (ACP tasks
/// record `raxor.acp`; deterministic handlers their handler key).
pub const LLM_EXECUTOR_KEY: &str = "llm";

/// Health probe budget: a local server that cannot answer
/// `GET /models` in 5s is reported not-ok, never waited on.
pub const HEALTH_TIMEOUT: Duration = Duration::from_secs(5);

/// One provider preset: a starting point the UI copies into the
/// profile's editable `llm_*` fields. Presets are not stored
/// server-side state; the profile row is authoritative.
pub fn presets() -> Value {
    json!([
        {
            "id": "omlx",
            "label": "oMLX (Apple Silicon)",
            "base_url": "http://127.0.0.1:8000/v1",
            "default_model": null,
            "api_key_required": false,
            "notes": "Start oMLX (menu-bar app or `omlx serve`); it serves an OpenAI-compatible API on port 8000. Pick a model id from the health check. Set an API key in oMLX + a secret ref here only if you enabled one."
        },
        {
            "id": "mlx-lm",
            "label": "MLX-LM server",
            "base_url": "http://127.0.0.1:8080/v1",
            "default_model": null,
            "api_key_required": false,
            "notes": "Run `mlx_lm.server --model <hf-repo-or-path>` (default port 8080). The model field is the id the server reports on /models, usually the repo/path you passed."
        },
        {
            "id": "ollama",
            "label": "Ollama",
            "base_url": "http://127.0.0.1:11434/v1",
            "default_model": null,
            "api_key_required": false,
            "notes": "Run `ollama serve` and `ollama pull <model>`; Ollama's OpenAI-compatible endpoint is /v1 on port 11434. No API key locally."
        },
        {
            "id": "lm-studio",
            "label": "LM Studio",
            "base_url": "http://127.0.0.1:1234/v1",
            "default_model": null,
            "api_key_required": false,
            "notes": "In LM Studio, load a model and start the local server (Developer tab, default port 1234). No API key unless you enabled auth in LM Studio."
        },
        {
            "id": "openai",
            "label": "OpenAI",
            "base_url": "https://api.openai.com/v1",
            "default_model": null,
            "api_key_required": true,
            "notes": "Hosted API: set llm_api_key_secret_ref to e.g. env:OPENAI_API_KEY and export that variable in the raxor-server environment. The key itself is never stored on the profile."
        },
        {
            "id": "generic",
            "label": "Generic OpenAI-compatible",
            "base_url": "http://127.0.0.1:8000/v1",
            "default_model": null,
            "api_key_required": false,
            "notes": "Any server speaking POST /chat/completions + GET /models. Edit base_url to the server's /v1 root (a trailing /chat/completions or /models is stripped)."
        }
    ])
}

/// GET /api/v1/llm-providers/presets -> [{id,label,base_url,
/// default_model,api_key_required,notes}] (bare array).
pub async fn list_presets(
    State(_st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
) -> ApiResult {
    let _ = crate::telemetry::owner_of(&identity)?;
    Ok(Json(presets()).into_response())
}

/// Normalize a user-supplied base URL to the API root requests are
/// appended to: trims whitespace/trailing slashes and strips a
/// trailing `/chat/completions` or `/models` if the user pasted a
/// full endpoint. `/v1` is kept when present and never invented —
/// some servers mount the API at the root. Only http/https.
pub fn normalize_base_url(raw: &str) -> Result<String, String> {
    let mut url = raw.trim().trim_end_matches('/').to_string();
    if url.is_empty() {
        return Err("llm base_url is required".into());
    }
    for suffix in ["/chat/completions", "/models"] {
        if let Some(stripped) = url.strip_suffix(suffix) {
            url = stripped.trim_end_matches('/').to_string();
            break;
        }
    }
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(format!(
            "llm base_url must start with http:// or https:// (got {url:?})"
        ));
    }
    // A bare scheme+host is fine; reject embedded credentials so a
    // key can never ride in the stored URL.
    let after_scheme = url.split("://").nth(1).unwrap_or("");
    let authority = after_scheme.split('/').next().unwrap_or("");
    if authority.contains('@') {
        return Err("llm base_url must not embed credentials; use llm_api_key_secret_ref".into());
    }
    if authority.is_empty() {
        return Err(format!("llm base_url has no host (got {url:?})"));
    }
    Ok(url)
}

/// Resolve a secret ref (`env:NAME` or bare `NAME`) against the
/// server environment. `Ok(None)` = no ref configured (call without
/// an auth header). A configured ref whose variable is unset/empty
/// is an error naming the variable — never the value, and never a
/// silent unauthenticated fallback.
pub fn resolve_secret_ref(secret_ref: Option<&str>) -> Result<Option<String>, String> {
    resolve_secret_ref_with(secret_ref, |name| std::env::var(name).ok())
}

/// Format-only check for profile validation: the env var need not
/// be set when the profile is saved (health/chat report that at
/// call time), but a malformed ref is rejected immediately.
pub fn validate_secret_ref_format(secret_ref: &str) -> Result<(), String> {
    resolve_secret_ref_with(Some(secret_ref), |_| Some("present".into())).map(|_| ())
}

fn resolve_secret_ref_with(
    secret_ref: Option<&str>,
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<Option<String>, String> {
    let Some(raw) = secret_ref.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let name = raw.strip_prefix("env:").unwrap_or(raw).trim();
    if name.is_empty()
        || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        || name.chars().next().is_some_and(|c| c.is_ascii_digit())
    {
        return Err(format!(
            "invalid llm_api_key_secret_ref {raw:?}: expected env:NAME or a bare \
             environment variable name"
        ));
    }
    match lookup(name).filter(|v| !v.is_empty()) {
        Some(value) => Ok(Some(value)),
        None => Err(format!(
            "llm_api_key_secret_ref names environment variable {name}, which is not \
             set in the raxor-server environment; export it where the server runs \
             or clear the secret ref"
        )),
    }
}

/// Effective LLM settings from a profile row (migration 0019).
#[derive(Debug, Clone)]
pub struct LlmConfig {
    pub preset: Option<String>,
    pub base_url: String,
    pub model: String,
    pub api_key_secret_ref: Option<String>,
    pub temperature: Option<f64>,
    pub max_tokens: Option<i64>,
}

impl LlmConfig {
    pub fn from_profile(profile: &Value) -> Result<Self, String> {
        let text = |key: &str| {
            profile[key]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let base_url =
            text("llm_base_url").ok_or_else(|| "llm profile has no llm_base_url".to_string())?;
        let model = text("llm_model").ok_or_else(|| "llm profile has no llm_model".to_string())?;
        Ok(Self {
            preset: text("llm_preset"),
            base_url: normalize_base_url(&base_url)?,
            model,
            api_key_secret_ref: text("llm_api_key_secret_ref"),
            temperature: profile["llm_temperature"].as_f64(),
            max_tokens: profile["llm_max_tokens"].as_i64(),
        })
    }

    /// Usage `provider_id`: the preset when known, else generic.
    pub fn provider_id(&self) -> &str {
        self.preset.as_deref().unwrap_or("openai-compatible")
    }
}

fn http_client(timeout: Option<Duration>) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder().connect_timeout(Duration::from_secs(10));
    if let Some(t) = timeout {
        builder = builder.timeout(t);
    }
    builder
        .build()
        .map_err(|e| format!("could not build HTTP client: {e}"))
}

/// Humanized provider error: status + the provider's own
/// `error.message` when it sent one, else a bounded body excerpt.
/// Never includes request headers (the key cannot leak here).
fn provider_error(status: reqwest::StatusCode, body: &str) -> String {
    let message = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| {
            v["error"]["message"]
                .as_str()
                .or_else(|| v["error"].as_str())
                .or_else(|| v["message"].as_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| body.trim().chars().take(300).collect());
    if message.is_empty() {
        format!("LLM provider returned HTTP {status}")
    } else {
        format!("LLM provider returned HTTP {status}: {message}")
    }
}

fn transport_error(base_url: &str, e: &reqwest::Error) -> String {
    if e.is_timeout() {
        format!(
            "LLM provider at {base_url} timed out — is the server running and the model loaded?"
        )
    } else if e.is_connect() {
        format!(
            "could not connect to LLM provider at {base_url} — is the standalone \
             server (oMLX/MLX-LM/Ollama/LM Studio/…) running?"
        )
    } else {
        // reqwest Display includes the URL but never headers/body.
        format!("LLM provider request to {base_url} failed: {e}")
    }
}

/// POST /api/v1/llm-providers/health {base_url, api_key_secret_ref?}
/// (camelCase aliases accepted) -> {ok, status, models, error,
/// base_url}. Always HTTP 200 for a well-formed request: an
/// unreachable/misconfigured provider is a health *result*, not a
/// server error. `status` is the provider HTTP status or null when
/// no response arrived; `models` are the ids from `GET {base}/models`.
pub async fn health(
    State(_st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(body): Json<Value>,
) -> ApiResult {
    let _ = crate::telemetry::owner_of(&identity)?;
    let raw_base = body["base_url"]
        .as_str()
        .or_else(|| body["baseUrl"].as_str())
        .unwrap_or("")
        .to_string();
    if raw_base.trim().is_empty() {
        return Err(bad("base_url is required"));
    }
    let secret_ref = body["api_key_secret_ref"]
        .as_str()
        .or_else(|| body["apiKeySecretRef"].as_str())
        .map(str::to_string);
    Ok(Json(check_health(&raw_base, secret_ref.as_deref()).await).into_response())
}

pub async fn check_health(raw_base: &str, secret_ref: Option<&str>) -> Value {
    let fail = |status: Option<u16>, base_url: &str, error: String| {
        json!({"ok": false, "status": status, "models": [],
               "error": error, "base_url": base_url})
    };
    let base_url = match normalize_base_url(raw_base) {
        Ok(u) => u,
        Err(e) => return fail(None, raw_base.trim(), e),
    };
    let api_key = match resolve_secret_ref(secret_ref) {
        Ok(k) => k,
        Err(e) => return fail(None, &base_url, e),
    };
    let client = match http_client(Some(HEALTH_TIMEOUT)) {
        Ok(c) => c,
        Err(e) => return fail(None, &base_url, e),
    };
    let mut request = client.get(format!("{base_url}/models"));
    if let Some(key) = &api_key {
        request = request.bearer_auth(key);
    }
    match request.send().await {
        Err(e) => fail(None, &base_url, transport_error(&base_url, &e)),
        Ok(resp) => {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            if !status.is_success() {
                return fail(
                    Some(status.as_u16()),
                    &base_url,
                    provider_error(status, &text),
                );
            }
            let models: Vec<String> = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| {
                    v["data"].as_array().map(|items| {
                        items
                            .iter()
                            .filter_map(|m| m["id"].as_str().map(str::to_string))
                            .collect()
                    })
                })
                .unwrap_or_default();
            json!({"ok": true, "status": status.as_u16(),
                   "models": models, "error": null, "base_url": base_url})
        }
    }
}

/// Provider-reported token usage, exactly as sent. Absent fields
/// stay `None` (unknown) — RAXOR never estimates them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LlmUsage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
}

fn parse_usage(v: &Value) -> Option<LlmUsage> {
    if !v.is_object() {
        return None;
    }
    let n = |x: &Value| x.as_u64();
    Some(LlmUsage {
        input_tokens: n(&v["prompt_tokens"]).or_else(|| n(&v["input_tokens"])),
        output_tokens: n(&v["completion_tokens"]).or_else(|| n(&v["output_tokens"])),
        cached_tokens: n(&v["prompt_tokens_details"]["cached_tokens"])
            .or_else(|| n(&v["input_tokens_details"]["cached_tokens"])),
    })
}

#[derive(Debug, Clone)]
pub enum LlmStreamEvent {
    Delta(String),
    Done {
        usage: Option<LlmUsage>,
        finish_reason: Option<String>,
        model: Option<String>,
    },
    Error(String),
}

pub(crate) const TOOL_CALLS_UNSUPPORTED: &str =
    "LLM provider returned tool_calls, which the direct LLM \
    executor does not support in v1 (text-only; no tools/function calling). Use an ACP \
    profile for tool-using agents.";

/// Start a streaming chat completion. Secret resolution happens
/// synchronously so a missing env var fails before any run state is
/// created. The returned handle aborts the HTTP request when the
/// caller cancels/times out. Exactly one terminal event (`Done` or
/// `Error`) is sent unless the caller aborts.
pub fn stream_chat(
    cfg: &LlmConfig,
    messages: Vec<Value>,
) -> Result<(mpsc::Receiver<LlmStreamEvent>, tokio::task::JoinHandle<()>), String> {
    let api_key = resolve_secret_ref(cfg.api_key_secret_ref.as_deref())?;
    let cfg = cfg.clone();
    let (tx, rx) = mpsc::channel::<LlmStreamEvent>(64);
    let handle = tokio::spawn(async move {
        if let Err(message) = stream_chat_inner(&cfg, api_key.as_deref(), messages, &tx).await {
            let _ = tx.send(LlmStreamEvent::Error(message)).await;
        }
    });
    Ok((rx, handle))
}

async fn stream_chat_inner(
    cfg: &LlmConfig,
    api_key: Option<&str>,
    messages: Vec<Value>,
    tx: &mpsc::Sender<LlmStreamEvent>,
) -> Result<(), String> {
    let client = http_client(None)?;
    let mut body = json!({
        "model": cfg.model,
        "messages": messages,
        "stream": true,
        "stream_options": {"include_usage": true},
    });
    if let Some(t) = cfg.temperature {
        body["temperature"] = json!(t);
    }
    if let Some(m) = cfg.max_tokens {
        body["max_tokens"] = json!(m);
    }
    // reqwest's `json` feature is not enabled in this workspace;
    // send the serialized body explicitly.
    let mut request = client
        .post(format!("{}/chat/completions", cfg.base_url))
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body.to_string());
    if let Some(key) = api_key {
        request = request.bearer_auth(key);
    }
    let resp = request
        .send()
        .await
        .map_err(|e| transport_error(&cfg.base_url, &e))?;
    let status = resp.status();
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        return Err(provider_error(status, &text));
    }
    let is_sse = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("text/event-stream"));
    if !is_sse {
        // Provider ignored stream=true and answered one JSON body:
        // read it whole rather than failing a working server.
        let text = resp
            .text()
            .await
            .map_err(|e| transport_error(&cfg.base_url, &e))?;
        let v: Value = serde_json::from_str(&text).map_err(|_| {
            format!(
                "LLM provider returned a non-streaming, non-JSON response: {}",
                text.trim().chars().take(300).collect::<String>()
            )
        })?;
        if let Some(message) = v["error"]["message"].as_str() {
            return Err(format!("LLM provider error: {message}"));
        }
        let choice = &v["choices"][0];
        if choice["message"]["tool_calls"]
            .as_array()
            .is_some_and(|calls| !calls.is_empty())
        {
            return Err(TOOL_CALLS_UNSUPPORTED.into());
        }
        if let Some(content) = choice["message"]["content"].as_str() {
            if !content.is_empty() {
                let _ = tx.send(LlmStreamEvent::Delta(content.to_string())).await;
            }
        }
        let _ = tx
            .send(LlmStreamEvent::Done {
                usage: parse_usage(&v["usage"]),
                finish_reason: choice["finish_reason"].as_str().map(str::to_string),
                model: v["model"].as_str().map(str::to_string),
            })
            .await;
        return Ok(());
    }
    let mut stream = resp.bytes_stream();
    let mut buffer = String::new();
    let mut usage: Option<LlmUsage> = None;
    let mut finish_reason: Option<String> = None;
    let mut model: Option<String> = None;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| transport_error(&cfg.base_url, &e))?;
        buffer.push_str(&String::from_utf8_lossy(&chunk));
        while let Some(pos) = buffer.find('\n') {
            let line: String = buffer.drain(..=pos).collect();
            let line = line.trim();
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data.is_empty() || data == "[DONE]" {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(data) else {
                continue; // keep-alive / partial frame noise
            };
            if let Some(message) = v["error"]["message"]
                .as_str()
                .or_else(|| v["error"].as_str())
            {
                return Err(format!("LLM provider error: {message}"));
            }
            if model.is_none() {
                model = v["model"].as_str().map(str::to_string);
            }
            if let Some(u) = parse_usage(&v["usage"]) {
                usage = Some(u);
            }
            let choice = &v["choices"][0];
            if choice["delta"]["tool_calls"]
                .as_array()
                .is_some_and(|calls| !calls.is_empty())
                || choice["message"]["tool_calls"]
                    .as_array()
                    .is_some_and(|calls| !calls.is_empty())
            {
                return Err(TOOL_CALLS_UNSUPPORTED.into());
            }
            if let Some(reason) = choice["finish_reason"].as_str() {
                finish_reason = Some(reason.to_string());
            }
            if let Some(content) = choice["delta"]["content"].as_str() {
                if !content.is_empty()
                    && tx
                        .send(LlmStreamEvent::Delta(content.to_string()))
                        .await
                        .is_err()
                {
                    return Ok(()); // caller went away (cancel)
                }
            }
        }
    }
    let _ = tx
        .send(LlmStreamEvent::Done {
            usage,
            finish_reason,
            model,
        })
        .await;
    Ok(())
}

/// Links a usage record to the task/run/workflow/conversation that
/// made the request (any may be absent).
#[derive(Default)]
pub struct LlmUsageLinks {
    pub task_id: Option<String>,
    pub run_id: Option<String>,
    pub workflow_run_id: Option<String>,
    pub workflow_template_id: Option<String>,
    pub conversation_id: Option<String>,
}

/// Record one LLM request in the usage ledger. Provider-reported
/// counts only: when the provider sent no usage the row still
/// records that a request happened, with every count unknown
/// (NULL) — never estimated, never zero-filled.
pub async fn record_llm_usage(
    pool: &crate::db::Db,
    owner_id: Option<&str>,
    cfg: &LlmConfig,
    usage: Option<LlmUsage>,
    response_model: Option<&str>,
    links: LlmUsageLinks,
) {
    let usage = usage.unwrap_or_default();
    let record = raxor_execution::UsageRecord {
        task_id: links.task_id,
        run_id: links.run_id,
        workflow_run_id: links.workflow_run_id,
        workflow_template_id: links.workflow_template_id,
        conversation_id: links.conversation_id,
        request_order: 1,
        timestamp_ms: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0),
        provider_id: Some(cfg.provider_id().to_string()),
        model: Some(response_model.unwrap_or(&cfg.model).to_string()),
        api: Some("openai-compatible".into()),
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        cached_tokens: usage.cached_tokens,
        semantics: raxor_execution::UsageSemantics::Delta,
        accounting_source: raxor_execution::AccountingSource::ProviderReported,
        ..raxor_execution::UsageRecord::new(format!("llm:{}", raxor_core::new_id()))
    };
    let _ = crate::telemetry::record_usage(pool, owner_id, record).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_url_normalization() {
        assert_eq!(
            normalize_base_url(" http://127.0.0.1:8000/v1/ ").unwrap(),
            "http://127.0.0.1:8000/v1"
        );
        assert_eq!(
            normalize_base_url("http://127.0.0.1:8000/v1/chat/completions").unwrap(),
            "http://127.0.0.1:8000/v1"
        );
        assert_eq!(
            normalize_base_url("http://127.0.0.1:11434/v1/models").unwrap(),
            "http://127.0.0.1:11434/v1"
        );
        // No /v1 invented for root-mounted servers.
        assert_eq!(
            normalize_base_url("http://localhost:8080").unwrap(),
            "http://localhost:8080"
        );
        assert!(normalize_base_url("127.0.0.1:8000/v1").is_err());
        assert!(normalize_base_url("").is_err());
        assert!(normalize_base_url("http://user:pass@127.0.0.1:8000/v1").is_err());
    }

    #[test]
    fn secret_ref_resolution() {
        let lookup = |name: &str| match name {
            "MY_KEY" => Some("s3cret".to_string()),
            _ => None,
        };
        assert_eq!(resolve_secret_ref_with(None, lookup).unwrap(), None);
        assert_eq!(resolve_secret_ref_with(Some("  "), lookup).unwrap(), None);
        assert_eq!(
            resolve_secret_ref_with(Some("env:MY_KEY"), lookup)
                .unwrap()
                .as_deref(),
            Some("s3cret")
        );
        assert_eq!(
            resolve_secret_ref_with(Some("MY_KEY"), lookup)
                .unwrap()
                .as_deref(),
            Some("s3cret")
        );
        let missing = resolve_secret_ref_with(Some("env:NOPE_KEY"), lookup).unwrap_err();
        assert!(missing.contains("NOPE_KEY"), "{missing}");
        assert!(resolve_secret_ref_with(Some("env:not a name"), lookup).is_err());
        assert!(resolve_secret_ref_with(Some("vault://x"), lookup).is_err());
    }

    #[test]
    fn presets_cover_standalone_servers() {
        let presets = presets();
        let ids: Vec<&str> = presets
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|p| p["id"].as_str())
            .collect();
        assert_eq!(
            ids,
            ["omlx", "mlx-lm", "ollama", "lm-studio", "openai", "generic"]
        );
        for p in presets.as_array().unwrap() {
            assert!(normalize_base_url(p["base_url"].as_str().unwrap()).is_ok());
        }
    }
}
