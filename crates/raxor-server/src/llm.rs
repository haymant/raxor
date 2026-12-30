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
//! Wave A adds OpenAI-compatible function calling: when the caller
//! sends `tools`, streamed/non-streamed `tool_calls` are parsed and
//! returned on `Done` for the server-side tool loop in
//! `llm_tools.rs`. When no tools are sent (tools disabled or no
//! workspace bound) a provider `tool_calls` reply still fails with
//! an explicit unsupported error instead of being dropped.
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
    /// Extra request headers (e.g. devtunnel
    /// X-Tunnel-Authorization). Values in llm_headers_json may
    /// be literals or env:NAME secret refs, resolved here;
    /// secrets never stored on the profile.
    pub headers: Vec<(String, String)>,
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
        let preset = text("llm_preset");
        Ok(Self {
            // Sane output cap when the profile leaves it unset:
            // local servers otherwise default huge (oMLX reported
            // max_tokens=32768), which inflates KV reservation
            // under a memory guard and invites runaway decode.
            // Explicit profile values always win.
            max_tokens: profile["llm_max_tokens"]
                .as_i64()
                .filter(|n| *n > 0)
                .or(Some(if is_local_preset(preset.as_deref()) {
                    4096
                } else {
                    8192
                })),
            preset,
            base_url: normalize_base_url(&base_url)?,
            model,
            api_key_secret_ref: text("llm_api_key_secret_ref"),
            temperature: profile["llm_temperature"].as_f64(),
            headers: parse_headers(&profile["llm_headers_json"])?,
        })
    }

    pub fn is_local(&self) -> bool {
        is_local_preset(self.preset.as_deref())
    }

    /// Usage `provider_id`: the preset when known, else generic.
    pub fn provider_id(&self) -> &str {
        self.preset.as_deref().unwrap_or("openai-compatible")
    }
}

/// Standalone local servers: large KV prefill runs on the user's
/// own memory budget (e.g. oMLX `--memory-guard-gb 25`), so the
/// tool loop applies local robustness defaults for these presets.
pub fn is_local_preset(preset: Option<&str>) -> bool {
    matches!(preset, Some("omlx" | "mlx-lm" | "ollama" | "lm-studio"))
}

fn parse_headers(raw: &Value) -> Result<Vec<(String, String)>, String> {
    let obj = match raw {
        Value::Null => return Ok(vec![]),
        Value::Object(o) => o.clone(),
        Value::String(s) if s.trim().is_empty() => return Ok(vec![]),
        Value::String(s) => serde_json::from_str::<serde_json::Map<String, Value>>(s)
            .map_err(|e| format!("llm_headers_json invalid: {e}"))?,
        _ => return Err("llm_headers_json must be a JSON object".into()),
    };
    let mut out = vec![];
    for (name, value) in obj {
        let Some(v) = value.as_str() else {
            return Err(format!("llm header {name} must be a string"));
        };
        let resolved = if let Some(env_name) = v.strip_prefix("env:") {
            std::env::var(env_name)
                .map_err(|_| format!("llm header {name} env var {env_name} is not set"))?
        } else {
            v.to_string()
        };
        out.push((name, resolved));
    }
    Ok(out)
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

/// Provider error text with the machine-readable `code`/`type`
/// preserved when present: callers classify failures (e.g.
/// `context_length_exceeded` -> compact-and-retry) on this text,
/// and some servers put the only useful signal in the code while
/// the human message stays generic.
fn provider_error_message(v: &Value) -> Option<String> {
    let message = v["error"]["message"]
        .as_str()
        .or_else(|| v["error"].as_str())
        .or_else(|| v["message"].as_str())?;
    let mut out = message.to_string();
    for key in ["code", "type"] {
        if let Some(code) = v["error"][key].as_str().filter(|c| !c.is_empty()) {
            out.push_str(&format!(" [{key}={code}]"));
        }
    }
    Some(out)
}

/// Humanized provider error: status + the provider's own
/// `error.message` when it sent one, else a bounded body excerpt.
/// Never includes request headers (the key cannot leak here).
fn provider_error(status: reqwest::StatusCode, body: &str) -> String {
    let message = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| provider_error_message(&v))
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

/// Context-window tokens from a provider `/models` entry, across
/// the field names local servers use (oMLX: `context`, vLLM:
/// `max_model_len`, llama.cpp: `n_ctx`, others: `context_length`
/// / `context_window` / `max_context_length`), including nested
/// `metadata`/`details` objects. None when unreported — never
/// invent a window.
pub fn model_context_tokens(model: &Value) -> Option<u64> {
    const FIELDS: [&str; 8] = [
        "context_window_tokens",
        "context_length",
        "context_window",
        "max_context_length",
        "max_model_len",
        "max_seq_len",
        "n_ctx",
        "context",
    ];
    for scope in [model, &model["metadata"], &model["details"]] {
        for field in FIELDS {
            if let Some(n) = scope[field].as_u64().filter(|n| *n >= 1024) {
                return Some(n);
            }
        }
    }
    None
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
            let parsed = serde_json::from_str::<Value>(&text).ok();
            let items: Vec<Value> = parsed
                .as_ref()
                .and_then(|v| v["data"].as_array().cloned())
                .unwrap_or_default();
            let models: Vec<String> = items
                .iter()
                .filter_map(|m| m["id"].as_str().map(str::to_string))
                .collect();
            // Provider model metadata (oMLX reports e.g.
            // "context": 65536 per model): surface the context
            // window so the UI ring/compaction can use the real
            // value instead of a hardcoded estimate.
            let model_details: Vec<Value> = items
                .iter()
                .filter_map(|m| {
                    let id = m["id"].as_str()?;
                    let mut detail = json!({"id": id});
                    if let Some(ctx) = model_context_tokens(m) {
                        detail["context_window_tokens"] = json!(ctx);
                    }
                    Some(detail)
                })
                .collect();
            json!({"ok": true, "status": status.as_u16(),
                   "models": models, "model_details": model_details,
                   "error": null, "base_url": base_url})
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

impl LlmUsage {
    /// Sum two provider-reported usages. A field stays `None`
    /// (unknown) unless every summed turn reported it — partial
    /// sums would understate, so unknown never becomes a number.
    pub fn aggregate(self, other: Option<LlmUsage>) -> LlmUsage {
        let Some(other) = other else { return self };
        let add = |a: Option<u64>, b: Option<u64>| match (a, b) {
            (Some(a), Some(b)) => Some(a + b),
            _ => None,
        };
        LlmUsage {
            input_tokens: add(self.input_tokens, other.input_tokens),
            output_tokens: add(self.output_tokens, other.output_tokens),
            cached_tokens: add(self.cached_tokens, other.cached_tokens),
        }
    }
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

/// One provider-requested function call, normalized across the
/// shapes OpenAI-compatible servers emit: streamed fragments
/// (`delta.tool_calls[]` with `index`, partial `function.arguments`),
/// a whole `message.tool_calls[]` (streamed or not), and the legacy
/// `function_call` object. `arguments` is the raw JSON text the
/// provider sent (some servers send an object; it is stringified).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LlmToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone)]
pub enum LlmStreamEvent {
    /// Response headers arrived; the provider accepted the
    /// request and is prefilling (no token yet). Lets callers
    /// distinguish slow KV prefill from a connection hang.
    Connected,
    Delta(String),
    /// Provider reasoning/thinking delta (`reasoning_content`,
    /// Qwen/oMLX/Unsloth shape) — folded Thought segment in
    /// chat, never part of the answer text.
    Reasoning(String),
    Done {
        usage: Option<LlmUsage>,
        finish_reason: Option<String>,
        model: Option<String>,
        /// Parsed tool calls for this turn (empty for a text turn).
        tool_calls: Vec<LlmToolCall>,
    },
    Error(String),
}

/// Accumulates streamed tool-call fragments keyed by `index`
/// (falling back to array position). Providers differ: OpenAI
/// streams id+name first then argument fragments; Ollama/LM Studio
/// may send the whole call in one chunk, repeat the id, or send
/// `arguments` as an object. Fragments with an empty name/id never
/// erase what an earlier fragment established.
#[derive(Default)]
struct ToolCallAccumulator {
    calls: std::collections::BTreeMap<i64, LlmToolCall>,
}

impl ToolCallAccumulator {
    fn ingest(&mut self, raw_calls: &Value) {
        let Some(items) = raw_calls.as_array() else {
            return;
        };
        for (pos, item) in items.iter().enumerate() {
            let index = item["index"].as_i64().unwrap_or(pos as i64);
            let entry = self.calls.entry(index).or_insert_with(|| LlmToolCall {
                id: String::new(),
                name: String::new(),
                arguments: String::new(),
            });
            if let Some(id) = item["id"].as_str().filter(|v| !v.is_empty()) {
                entry.id = id.to_string();
            }
            let function = if item["function"].is_object() {
                &item["function"]
            } else {
                item
            };
            if let Some(name) = function["name"].as_str().filter(|v| !v.is_empty()) {
                entry.name = name.to_string();
            }
            match &function["arguments"] {
                Value::String(fragment) => entry.arguments.push_str(fragment),
                Value::Null => {}
                other => entry.arguments = other.to_string(),
            }
        }
    }

    fn ingest_legacy_function_call(&mut self, raw: &Value) {
        if !raw.is_object() {
            return;
        }
        self.ingest(&json!([{
            "index": 0,
            "id": raw["id"].clone(),
            "function": {
                "name": raw["name"].clone(),
                "arguments": raw["arguments"].clone(),
            },
        }]));
    }

    fn finish(self) -> Vec<LlmToolCall> {
        self.calls
            .into_iter()
            .filter(|(_, call)| !call.name.is_empty())
            .enumerate()
            .map(|(n, (_, mut call))| {
                if call.id.is_empty() {
                    call.id = format!("call_{n}");
                }
                if call.arguments.trim().is_empty() {
                    call.arguments = "{}".into();
                }
                call
            })
            .collect()
    }
}

pub(crate) const TOOL_CALLS_UNSUPPORTED: &str =
    "LLM provider returned tool_calls but no tools were offered for this run \
    (tools disabled on the profile, or no workspace/worktree bound for the \
    builtin tools and no MCP servers configured). Enable tools on the LLM \
    profile and bind a workspace, or use an ACP profile.";

/// Start a streaming chat completion. Secret resolution happens
/// synchronously so a missing env var fails before any run state is
/// created. The returned handle aborts the HTTP request when the
/// caller cancels/times out. Exactly one terminal event (`Done` or
/// `Error`) is sent unless the caller aborts.
pub fn stream_chat(
    cfg: &LlmConfig,
    messages: Vec<Value>,
) -> Result<(mpsc::Receiver<LlmStreamEvent>, tokio::task::JoinHandle<()>), String> {
    stream_chat_with_tools(cfg, messages, None)
}

/// `stream_chat` with OpenAI-compatible function definitions
/// (`tools: [{type:"function", function:{name,description,
/// parameters}}]`, `tool_choice:"auto"`). `None`/empty sends no
/// tools field at all, preserving the text-only wire shape (and
/// the unsupported-tool_calls error) for servers/models without
/// function calling.
pub fn stream_chat_with_tools(
    cfg: &LlmConfig,
    messages: Vec<Value>,
    tools: Option<Vec<Value>>,
) -> Result<(mpsc::Receiver<LlmStreamEvent>, tokio::task::JoinHandle<()>), String> {
    let api_key = resolve_secret_ref(cfg.api_key_secret_ref.as_deref())?;
    let cfg = cfg.clone();
    let tools = tools.filter(|t| !t.is_empty());
    let (tx, rx) = mpsc::channel::<LlmStreamEvent>(64);
    let handle = tokio::spawn(async move {
        if let Err(message) =
            stream_chat_inner(&cfg, api_key.as_deref(), messages, tools, &tx).await
        {
            let _ = tx.send(LlmStreamEvent::Error(message)).await;
        }
    });
    Ok((rx, handle))
}

async fn stream_chat_inner(
    cfg: &LlmConfig,
    api_key: Option<&str>,
    messages: Vec<Value>,
    tools: Option<Vec<Value>>,
    tx: &mpsc::Sender<LlmStreamEvent>,
) -> Result<(), String> {
    let tools_offered = tools.is_some();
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
    if let Some(tools) = tools {
        body["tools"] = json!(tools);
        body["tool_choice"] = json!("auto");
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
    for (name, value) in &cfg.headers {
        request = request.header(name.as_str(), value.as_str());
    }
    let resp = request
        .send()
        .await
        .map_err(|e| transport_error(&cfg.base_url, &e))?;
    let status = resp.status();
    if status.is_success() {
        let _ = tx.send(LlmStreamEvent::Connected).await;
    }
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
        if let Some(message) = provider_error_message(&v) {
            return Err(format!("LLM provider error: {message}"));
        }
        let choice = &v["choices"][0];
        let mut acc = ToolCallAccumulator::default();
        acc.ingest(&choice["message"]["tool_calls"]);
        acc.ingest_legacy_function_call(&choice["message"]["function_call"]);
        let tool_calls = acc.finish();
        if !tool_calls.is_empty() && !tools_offered {
            return Err(TOOL_CALLS_UNSUPPORTED.into());
        }
        if let Some(reasoning) = choice["message"]["reasoning_content"].as_str() {
            if !reasoning.is_empty() {
                let _ = tx
                    .send(LlmStreamEvent::Reasoning(reasoning.to_string()))
                    .await;
            }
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
                tool_calls,
            })
            .await;
        return Ok(());
    }
    let mut stream = resp.bytes_stream();
    let mut buffer = String::new();
    let mut usage: Option<LlmUsage> = None;
    let mut finish_reason: Option<String> = None;
    let mut model: Option<String> = None;
    let mut tool_acc = ToolCallAccumulator::default();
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
            if let Some(message) = provider_error_message(&v) {
                return Err(format!("LLM provider error: {message}"));
            }
            if model.is_none() {
                model = v["model"].as_str().map(str::to_string);
            }
            if let Some(u) = parse_usage(&v["usage"]) {
                usage = Some(u);
            }
            let choice = &v["choices"][0];
            tool_acc.ingest(&choice["delta"]["tool_calls"]);
            tool_acc.ingest(&choice["message"]["tool_calls"]);
            tool_acc.ingest_legacy_function_call(&choice["delta"]["function_call"]);
            tool_acc.ingest_legacy_function_call(&choice["message"]["function_call"]);
            if let Some(reason) = choice["finish_reason"].as_str() {
                finish_reason = Some(reason.to_string());
            }
            if let Some(reasoning) = choice["delta"]["reasoning_content"].as_str() {
                if !reasoning.is_empty()
                    && tx
                        .send(LlmStreamEvent::Reasoning(reasoning.to_string()))
                        .await
                        .is_err()
                {
                    return Ok(());
                }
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
    let tool_calls = tool_acc.finish();
    if !tool_calls.is_empty() && !tools_offered {
        return Err(TOOL_CALLS_UNSUPPORTED.into());
    }
    if tool_calls.is_empty() && finish_reason.as_deref() == Some("tool_calls") {
        return Err(
            "LLM provider finished with finish_reason=tool_calls but sent no \
             parseable tool call (name missing); refusing to pretend the turn \
             completed"
                .into(),
        );
    }
    let _ = tx
        .send(LlmStreamEvent::Done {
            usage,
            finish_reason,
            model,
            tool_calls,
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
    record_llm_usage_ordered(pool, owner_id, cfg, usage, response_model, links, 1).await
}

/// One usage row per provider request; the tool loop records each
/// turn with its 1-based `request_order` so per-turn usage and the
/// aggregate are both recoverable from the ledger.
#[allow(clippy::too_many_arguments)]
pub async fn record_llm_usage_ordered(
    pool: &crate::db::Db,
    owner_id: Option<&str>,
    cfg: &LlmConfig,
    usage: Option<LlmUsage>,
    response_model: Option<&str>,
    links: LlmUsageLinks,
    request_order: u64,
) {
    let usage = usage.unwrap_or_default();
    let record = raxor_execution::UsageRecord {
        task_id: links.task_id,
        run_id: links.run_id,
        workflow_run_id: links.workflow_run_id,
        workflow_template_id: links.workflow_template_id,
        conversation_id: links.conversation_id,
        request_order,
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
    fn model_context_tokens_across_provider_field_names() {
        // oMLX shape (LI 2026-12-27).
        assert_eq!(
            model_context_tokens(&json!({"id": "m", "context": 65536})),
            Some(65536)
        );
        assert_eq!(
            model_context_tokens(&json!({"id": "m", "max_model_len": 32768})),
            Some(32768)
        );
        assert_eq!(
            model_context_tokens(&json!({"id": "m", "metadata": {"context_length": 8192}})),
            Some(8192)
        );
        assert_eq!(model_context_tokens(&json!({"id": "m"})), None);
        assert_eq!(
            model_context_tokens(&json!({"id": "m", "context": 12})),
            None,
            "implausibly small values are not a window"
        );
    }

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
    fn tool_call_fragments_accumulate() {
        // OpenAI-style: id+name first, argument fragments after,
        // second call interleaved by index.
        let mut acc = ToolCallAccumulator::default();
        acc.ingest(&json!([{"index": 0, "id": "call_a", "type": "function",
            "function": {"name": "read", "arguments": ""}}]));
        acc.ingest(&json!([{"index": 1, "id": "call_b", "type": "function",
            "function": {"name": "grep", "arguments": "{\"pattern\":\"x\"}"}}]));
        acc.ingest(&json!([{"index": 0,
            "function": {"arguments": "{\"path\":"}}]));
        acc.ingest(&json!([{"index": 0,
            "function": {"arguments": "\"a.txt\"}"}}]));
        let calls = acc.finish();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].id, "call_a");
        assert_eq!(calls[0].arguments, "{\"path\":\"a.txt\"}");
        assert_eq!(calls[1].name, "grep");
        // Whole-call chunk, object arguments, missing id (some
        // local servers): id synthesized, arguments stringified.
        let mut acc = ToolCallAccumulator::default();
        acc.ingest(&json!([{"type": "function",
            "function": {"name": "bash", "arguments": {"command": "ls"}}}]));
        let calls = acc.finish();
        assert_eq!(calls[0].id, "call_0");
        assert_eq!(calls[0].arguments, "{\"command\":\"ls\"}");
        // Legacy function_call.
        let mut acc = ToolCallAccumulator::default();
        acc.ingest_legacy_function_call(&json!({"name": "read", "arguments": "{\"path\":\"b\"}"}));
        assert_eq!(acc.finish()[0].name, "read");
        // Nameless fragments never become calls.
        let mut acc = ToolCallAccumulator::default();
        acc.ingest(&json!([{"index": 0, "function": {"arguments": "{}"}}]));
        assert!(acc.finish().is_empty());
    }

    #[test]
    fn usage_aggregate_keeps_unknown_unknown() {
        let a = LlmUsage {
            input_tokens: Some(10),
            output_tokens: Some(5),
            cached_tokens: None,
        };
        let b = LlmUsage {
            input_tokens: Some(20),
            output_tokens: None,
            cached_tokens: Some(3),
        };
        let sum = a.aggregate(Some(b));
        assert_eq!(sum.input_tokens, Some(30));
        assert_eq!(sum.output_tokens, None);
        assert_eq!(sum.cached_tokens, None);
        assert_eq!(a.aggregate(None), a);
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
