//! OpenAI-compatible LLM proxy: the `--proxy` gateway also
//! exposes the operator's local OpenAI-compatible server
//! (Unsloth :8888, Ollama, LM Studio, …) under `/v1/*`, so a
//! single tunnel (ngrok) serves both ACP agents
//! (`/acp/v1/<agent>`, see `acp_proxy.rs`) and local models
//! to a remote RAXOR / other apps.
//!
//! - `GET  /v1/models` (aggregated across upstreams AND
//!   output modalities: Unsloth's default list is text/chat
//!   only, so with no query the proxy also asks
//!   `?output_modalities=image|audio|video|embedding|decisions`,
//!   dedupes, and annotates `raxor_output_modalities`;
//!   an explicit `?output_modalities=X` passes through)
//! - `GET  /v1/models/{id}` (id URL-encoded, slashes ok)
//! - `POST /v1/chat/completions` (JSON + SSE streaming)
//! - `POST /v1/completions`, `/v1/decisions`, `/v1/rerank`
//! - `POST /v1/embeddings`
//! - `POST /v1/audio/speech` + `/v1/audio/generate`
//!   (binary audio), `/v1/audio/transcriptions` +
//!   `/v1/audio/translations` (multipart upload)
//! - `POST /v1/images/generations|edits|variations`
//! - `POST /v1/videos` (+ legacy `/v1/videos/generations`),
//!   `GET|DELETE /v1/videos/{id}`,
//!   `GET /v1/videos/{id}/content` (async job poll/download)
//!
//! Allowlisted routes only — no generic `/v1/*` passthrough,
//! and Unsloth's internal JWT `/api/*` inventory is never
//! proxied (sk-key `/v1` surface only).
//!
//! Model-switch guard (default on): local servers such as
//! Unsloth load a model on request, so a request naming a
//! different model may evict/interrupt work still running
//! on the loaded one. Per upstream (keyed by base URL), the
//! proxy therefore tracks in-flight requests by model:
//! same-model requests run concurrently, a different model
//! waits for the in-flight batch to drain, strict FIFO by
//! model batch (once a different model queues, later
//! requests queue behind it even if they match the active
//! model — no starvation, no switch under load). The model
//! is the JSON/multipart `model` field after route-prefix
//! stripping; absent/`"default"` is scoped per endpoint
//! (`default@chat/completions`, `default@embeddings`, …)
//! because each modality's default is a different physical
//! model, so chat/embed → TTS → ASR → image/video phases
//! serialise automatically. A permit is held until the
//! response stream ends (streaming chat included). Async
//! video create converts its permit into a lease held
//! until a poll reports `completed`/`failed`, the content
//! is downloaded, the job is deleted, or the lease expires.
//! `GET /v1/models[/{id}]` and video poll/content/delete
//! never queue (they load no model; poll is how a lease
//! releases). Config: `RAXOR_LLM_PROXY_MODEL_GUARD=queue|off`
//! (default `queue`), `..._MODEL_GUARD_TIMEOUT_SECS`
//! (default 600, then an honest OpenAI-style 503),
//! `..._MODEL_GUARD_VIDEO_LEASE_SECS` (default 1800).
//!
//! Only in `--proxy` mode (`RAXOR_ACP_PROXY=1`); otherwise
//! 404. Auth is the normal RAXOR API-key middleware (`run`
//! scope for every `/v1/*` route, including `GET /v1/models`).
//! The caller's RAXOR key is never forwarded upstream: the
//! upstream `Authorization` header, when set, comes from
//! `--llm-key env:UNSLOTH_TOKEN` (preferred; literal
//! `--llm-key <token>` also accepted) or
//! `RAXOR_LLM_PROXY_KEY` (default upstream) /
//! `RAXOR_LLM_PROXY_KEY_<NAME>` (named upstream) in the
//! server environment, flag winning over env, and is never
//! logged. The remote caller only ever holds the RAXOR key;
//! the local-model token stays between proxy and upstream.
//!
//! Upstreams: `--llm-url URL` / `RAXOR_LLM_PROXY_URL` is the
//! default upstream (default `http://127.0.0.1:8888` in proxy
//! mode when nothing is configured). Repeatable
//! `--llm name=url` adds named upstreams routed by model
//! prefix: `model: "name/<model>"` goes to that upstream
//! with the prefix stripped. Unprefixed models (including
//! ids that contain `/`, e.g. `unsloth/Qwen…`) go to the
//! default upstream unchanged. A base URL may be the server
//! root (`http://127.0.0.1:8888`) or its `/v1` base
//! (`http://127.0.0.1:8888/v1`).

use axum::body::{Body, Bytes};
use axum::extract::OriginalUri;
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const DEFAULT_LLM_URL: &str = "http://127.0.0.1:8888";
/// Hard request-body ceiling for the proxy routes (audio
/// uploads / base64 images); `RAXOR_LLM_PROXY_MAX_BODY_BYTES`
/// may lower it.
pub const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;
/// Media uploads (video/image/audio reference files) get a
/// larger ceiling; still buffered, so bounded.
pub const MAX_MEDIA_BODY_BYTES: usize = 256 * 1024 * 1024;
/// Modalities probed for discovery when the caller does not
/// pass `output_modalities` (Unsloth hides non-text models
/// from the default list).
pub const DISCOVERY_MODALITIES: &[&str] = &["image", "audio", "video", "embedding", "decisions"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upstream {
    /// `None` = default upstream; `Some(name)` = named route.
    pub name: Option<String>,
    /// Normalized base: scheme://host[:port][/prefix], no
    /// trailing slash, no credentials, no query.
    pub base: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyConfig {
    pub default: Option<Upstream>,
    pub named: Vec<Upstream>,
}

impl ProxyConfig {
    fn all(&self) -> Vec<&Upstream> {
        self.default.iter().chain(self.named.iter()).collect()
    }
    fn named(&self, name: &str) -> Option<&Upstream> {
        self.named.iter().find(|u| u.name.as_deref() == Some(name))
    }
}

/// CLI flags parsed by `main`: `--llm-url URL|--llm-url=URL`,
/// repeatable `--llm name=url|--llm=name=url`, and
/// `--llm-key env:VAR|--llm-key <token>` (default upstream)
/// / repeatable `--llm-key name=env:VAR` (named upstream).
/// Key specs are secrets: `Debug` redacts them.
#[derive(Default, Clone, PartialEq, Eq)]
pub struct LlmCliArgs {
    pub url: Option<String>,
    pub routes: Vec<(String, String)>,
    /// (route name or None for default, key spec `env:VAR`
    /// or literal token).
    pub keys: Vec<(Option<String>, String)>,
    pub invalid: Vec<String>,
}

impl std::fmt::Debug for LlmCliArgs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LlmCliArgs")
            .field("url", &self.url)
            .field("routes", &self.routes)
            .field("keys", &format!("<{} redacted>", self.keys.len()))
            .field("invalid", &self.invalid.len())
            .finish()
    }
}

/// Resolve a `--llm-key` spec: `env:VAR` reads the server
/// environment (preferred — secret stays out of argv/`ps`),
/// anything else is the literal token. Errors name only the
/// variable, never a value.
pub fn resolve_key_spec(
    spec: &str,
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<String, String> {
    if let Some(var) = spec.strip_prefix("env:") {
        if var.is_empty() || !var.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(format!("invalid --llm-key env var name {var:?}"));
        }
        lookup(var)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| {
                format!(
                    "--llm-key env:{var}: environment variable {var} is unset or empty; export it before starting raxor-server"
                )
            })
    } else if spec.trim().is_empty() {
        Err("--llm-key value is empty".into())
    } else {
        Ok(spec.to_string())
    }
}

pub fn parse_llm_cli_args(args: &[String]) -> LlmCliArgs {
    let mut out = LlmCliArgs::default();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        let (flag, inline) = if let Some(v) = a.strip_prefix("--llm-url=") {
            ("--llm-url", Some(v.to_string()))
        } else if let Some(v) = a.strip_prefix("--llm-key=") {
            ("--llm-key", Some(v.to_string()))
        } else if let Some(v) = a.strip_prefix("--llm=") {
            ("--llm", Some(v.to_string()))
        } else if a == "--llm-url" || a == "--llm" || a == "--llm-key" {
            (a.as_str(), None)
        } else {
            i += 1;
            continue;
        };
        let value = match inline {
            Some(v) => Some(v),
            None => {
                i += 1;
                args.get(i).cloned()
            }
        };
        match (flag, value) {
            ("--llm-url", Some(v)) if !v.trim().is_empty() => out.url = Some(v),
            ("--llm", Some(v)) => match v.split_once('=') {
                Some((name, url)) if valid_route_name(name) && !url.trim().is_empty() => {
                    out.routes.push((name.to_string(), url.to_string()))
                }
                _ => out.invalid.push(v),
            },
            // `--llm-key env:VAR` / literal token = default
            // upstream; `--llm-key name=env:VAR` = named route
            // (env: form only, so literal tokens containing
            // `=` stay unambiguous).
            ("--llm-key", Some(v)) if !v.trim().is_empty() => match v.split_once('=') {
                Some((name, spec)) if valid_route_name(name) && spec.starts_with("env:") => {
                    out.keys.push((Some(name.to_string()), spec.to_string()))
                }
                _ => out.keys.push((None, v)),
            },
            (_, other) => out.invalid.push(other.unwrap_or_default()),
        }
        i += 1;
    }
    out
}

/// Apply `--llm*` flags to the environment the handlers read.
/// Returns true when any LLM flag was present (which, like a
/// preset ACP flag, enables proxy mode).
pub fn apply_llm_cli_args(args: &[String]) -> bool {
    let parsed = parse_llm_cli_args(args);
    for bad in &parsed.invalid {
        // Never echo a value that might be a key.
        let shown = if bad.starts_with("env:") || bad.contains("://") {
            format!("{bad:?}")
        } else {
            "<redacted>".to_string()
        };
        eprintln!(
            "ignoring invalid --llm value: {shown} (want --llm name=url / --llm-key env:VAR)"
        );
    }
    let mut any = false;
    if let Some(url) = &parsed.url {
        std::env::set_var("RAXOR_LLM_PROXY_URL", url);
        any = true;
    }
    if !parsed.routes.is_empty() {
        let spec = parsed
            .routes
            .iter()
            .map(|(n, u)| format!("{n}={u}"))
            .collect::<Vec<_>>()
            .join("\n");
        std::env::set_var("RAXOR_LLM_PROXY_ROUTES", spec);
        any = true;
    }
    // --llm-key wins over RAXOR_LLM_PROXY_KEY* env. Resolved
    // value goes to the env slot handlers read; never logged.
    for (name, spec) in &parsed.keys {
        any = true;
        match resolve_key_spec(spec, |v| std::env::var(v).ok()) {
            Ok(key) => {
                let var = match name {
                    None => "RAXOR_LLM_PROXY_KEY".to_string(),
                    Some(n) => format!(
                        "RAXOR_LLM_PROXY_KEY_{}",
                        n.to_ascii_uppercase().replace('-', "_")
                    ),
                };
                std::env::set_var(var, key);
            }
            Err(e) => eprintln!("warning: {e}"),
        }
    }
    any
}

fn valid_route_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// Normalize an upstream base URL; rejects credentials in the
/// URL (keys belong in `RAXOR_LLM_PROXY_KEY*` env, never in a
/// logged/echoed URL) and non-http(s) schemes.
pub fn normalize_base(raw: &str) -> Result<String, String> {
    let url = reqwest::Url::parse(raw.trim())
        .map_err(|e| format!("invalid LLM proxy upstream URL {raw:?}: {e}"))?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err(format!("LLM proxy upstream URL must be http(s): {raw:?}"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(
            "LLM proxy upstream URL must not embed credentials; use RAXOR_LLM_PROXY_KEY".into(),
        );
    }
    if url.host_str().is_none() {
        return Err(format!("LLM proxy upstream URL has no host: {raw:?}"));
    }
    // host_str keeps IPv6 brackets.
    let mut base = format!("{}://{}", url.scheme(), url.host_str().unwrap());
    if let Some(port) = url.port() {
        base.push_str(&format!(":{port}"));
    }
    let path = url.path().trim_end_matches('/');
    base.push_str(path);
    Ok(base)
}

/// Full upstream URL for an OpenAI path (`chat/completions`,
/// `models`, …): a base already ending in `/v1` is the API
/// base; any other base gets `/v1` appended.
pub fn upstream_url(base: &str, openai_path: &str) -> String {
    if base.ends_with("/v1") {
        format!("{base}/{openai_path}")
    } else {
        format!("{base}/v1/{openai_path}")
    }
}

/// Resolve config from env values (pure for tests).
/// `url_env`: `RAXOR_LLM_PROXY_URL`; `routes_env`:
/// `RAXOR_LLM_PROXY_ROUTES` (newline/semicolon `name=url`).
/// Nothing configured = implicit default Unsloth :8888;
/// named routes alone = no implicit default.
pub fn config_from_env(
    url_env: Option<&str>,
    routes_env: Option<&str>,
) -> Result<ProxyConfig, String> {
    let mut named = Vec::new();
    for entry in routes_env
        .unwrap_or_default()
        .split(['\n', ';'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let (name, url) = entry
            .split_once('=')
            .ok_or_else(|| format!("invalid RAXOR_LLM_PROXY_ROUTES entry {entry:?}"))?;
        if !valid_route_name(name) {
            return Err(format!("invalid LLM proxy route name {name:?}"));
        }
        if named
            .iter()
            .any(|u: &Upstream| u.name.as_deref() == Some(name))
        {
            return Err(format!("duplicate LLM proxy route name {name:?}"));
        }
        named.push(Upstream {
            name: Some(name.to_string()),
            base: normalize_base(url)?,
        });
    }
    let default = match url_env.map(str::trim).filter(|s| !s.is_empty()) {
        Some(url) => Some(Upstream {
            name: None,
            base: normalize_base(url)?,
        }),
        None if named.is_empty() => Some(Upstream {
            name: None,
            base: DEFAULT_LLM_URL.to_string(),
        }),
        None => None,
    };
    Ok(ProxyConfig { default, named })
}

fn load_config() -> Result<ProxyConfig, String> {
    config_from_env(
        std::env::var("RAXOR_LLM_PROXY_URL").ok().as_deref(),
        std::env::var("RAXOR_LLM_PROXY_ROUTES").ok().as_deref(),
    )
}

pub fn max_body_bytes() -> usize {
    max_body_bytes_for("")
}

pub fn max_body_bytes_for(openai_path: &str) -> usize {
    let ceiling = if openai_path.starts_with("videos")
        || openai_path.starts_with("images")
        || openai_path.starts_with("audio")
    {
        MAX_MEDIA_BODY_BYTES
    } else {
        MAX_BODY_BYTES
    };
    std::env::var("RAXOR_LLM_PROXY_MAX_BODY_BYTES")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|v| *v > 0)
        .map(|v| v.min(ceiling))
        .unwrap_or(ceiling)
}

fn connect_timeout() -> Duration {
    Duration::from_secs(
        std::env::var("RAXOR_LLM_PROXY_CONNECT_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|v| *v > 0)
            .unwrap_or(10),
    )
}

/// Idle budget: time to response headers, and between stream
/// chunks. Local model loading / first token can be slow, so
/// this is generous; there is no total-duration cap on a
/// stream that keeps producing.
fn read_timeout() -> Duration {
    Duration::from_secs(
        std::env::var("RAXOR_LLM_PROXY_READ_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|v| *v > 0)
            .unwrap_or(300),
    )
}

fn upstream_key(upstream: &Upstream) -> Option<String> {
    let var = match &upstream.name {
        None => "RAXOR_LLM_PROXY_KEY".to_string(),
        Some(name) => format!(
            "RAXOR_LLM_PROXY_KEY_{}",
            name.to_ascii_uppercase().replace('-', "_")
        ),
    };
    std::env::var(var).ok().filter(|v| !v.is_empty())
}

fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(connect_timeout())
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("llm proxy http client")
    })
}

fn openai_error(status: StatusCode, message: &str, code: &str) -> Response {
    (
        status,
        Json(json!({"error": {
            "message": message,
            "type": "raxor_llm_proxy_error",
            "code": code,
        }})),
    )
        .into_response()
}

fn proxy_disabled() -> Response {
    openai_error(
        StatusCode::NOT_FOUND,
        "LLM proxy disabled; start raxor-server with --proxy (optionally --llm-url URL / --llm name=url)",
        "llm_proxy_disabled",
    )
}

/// Choose the upstream for a model id. Returns the upstream
/// and the model id to send it (prefix stripped for named
/// routes; unchanged for the default).
pub fn route_model<'a>(
    cfg: &'a ProxyConfig,
    model: Option<&str>,
) -> Result<(&'a Upstream, Option<String>), String> {
    if let Some(model) = model {
        if let Some((prefix, rest)) = model.split_once('/') {
            if let Some(up) = cfg.named(prefix) {
                if rest.is_empty() {
                    return Err(format!("model {model:?} has an empty upstream model id"));
                }
                return Ok((up, Some(rest.to_string())));
            }
        }
    }
    match &cfg.default {
        Some(up) => Ok((up, model.map(str::to_string))),
        None => Err(format!(
            "no default LLM upstream configured; prefix the model with a route name ({})",
            cfg.named
                .iter()
                .filter_map(|u| u.name.as_deref())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// Extract `model` from a JSON body, if present.
fn json_model(body: &[u8]) -> Option<String> {
    serde_json::from_slice::<Value>(body)
        .ok()?
        .get("model")?
        .as_str()
        .map(str::to_string)
}

/// Rewrite the JSON `model` field (named-route prefix strip).
/// Non-JSON bodies pass through unchanged.
fn rewrite_json_model(body: Bytes, model: &str) -> Bytes {
    match serde_json::from_slice::<Value>(&body) {
        Ok(mut v) if v.get("model").is_some() => {
            v["model"] = json!(model);
            Bytes::from(v.to_string())
        }
        _ => body,
    }
}

/// Extract the `model` field from a multipart body (audio
/// transcriptions) without a multipart parser dependency:
/// the field part is `name="model"` then a blank line then
/// the value up to the next boundary.
fn multipart_model(body: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(body);
    let idx = text.find("name=\"model\"")?;
    let rest = &text[idx..];
    let start = rest.find("\r\n\r\n").map(|p| p + 4)?;
    let value = &rest[start..];
    let end = value.find("\r\n").unwrap_or(value.len());
    let value = value[..end].trim();
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

/// Replace the multipart `model` field value in place
/// (prefix strip). Only the first exact field-value
/// occurrence after `name="model"` is touched.
fn rewrite_multipart_model(body: Bytes, old: &str, new: &str) -> Bytes {
    let text = String::from_utf8_lossy(&body).into_owned();
    let Some(idx) = text.find("name=\"model\"") else {
        return body;
    };
    let Some(rel) = text[idx..].find(old) else {
        return body;
    };
    let at = idx + rel;
    let mut out = Vec::with_capacity(body.len());
    out.extend_from_slice(&body[..at]);
    out.extend_from_slice(new.as_bytes());
    out.extend_from_slice(&body[at + old.len()..]);
    Bytes::from(out)
}

/// Request headers forwarded upstream: an allowlist, so the
/// caller's RAXOR key / cookies / host never leak to the
/// local model server.
fn forward_headers(headers: &HeaderMap) -> Vec<(HeaderName, HeaderValue)> {
    const ALLOW: &[&str] = &[
        "content-type",
        "accept",
        "accept-language",
        "idempotency-key",
        "openai-beta",
        "x-request-id",
        "range",
    ];
    ALLOW
        .iter()
        .filter_map(|name| {
            headers
                .get(*name)
                .map(|v| (HeaderName::from_static(name), v.clone()))
        })
        .collect()
}

fn is_hop_by_hop(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "content-length"
    )
}

/// Model-switch guard settings, read from the environment
/// per request (like the other proxy knobs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuardSettings {
    pub enabled: bool,
    pub wait_timeout: Duration,
    pub video_lease: Duration,
}

impl Default for GuardSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            wait_timeout: Duration::from_secs(600),
            video_lease: Duration::from_secs(1800),
        }
    }
}

/// Pure env parsing for tests. Unknown guard mode falls
/// back to the safe default (`queue`) with a warning;
/// unparseable durations fall back to the defaults. A
/// timeout/lease of 0 is honoured (fail fast / no hold).
pub fn guard_settings_from_env(
    mode: Option<&str>,
    timeout_secs: Option<&str>,
    lease_secs: Option<&str>,
) -> (GuardSettings, Option<String>) {
    let mut settings = GuardSettings::default();
    let mut warning = None;
    match mode.map(str::trim).filter(|v| !v.is_empty()) {
        None => {}
        Some(v) if v.eq_ignore_ascii_case("queue") => {}
        Some(v) if v.eq_ignore_ascii_case("off") => settings.enabled = false,
        Some(v) => {
            warning = Some(format!(
                "ignoring RAXOR_LLM_PROXY_MODEL_GUARD={v:?} (want queue|off); guard stays on"
            ));
        }
    }
    if let Some(secs) = timeout_secs.and_then(|v| v.trim().parse::<u64>().ok()) {
        settings.wait_timeout = Duration::from_secs(secs);
    }
    if let Some(secs) = lease_secs.and_then(|v| v.trim().parse::<u64>().ok()) {
        settings.video_lease = Duration::from_secs(secs);
    }
    (settings, warning)
}

fn guard_settings() -> GuardSettings {
    let (settings, warning) = guard_settings_from_env(
        std::env::var("RAXOR_LLM_PROXY_MODEL_GUARD").ok().as_deref(),
        std::env::var("RAXOR_LLM_PROXY_MODEL_GUARD_TIMEOUT_SECS")
            .ok()
            .as_deref(),
        std::env::var("RAXOR_LLM_PROXY_MODEL_GUARD_VIDEO_LEASE_SECS")
            .ok()
            .as_deref(),
    );
    if let Some(warning) = warning {
        eprintln!("warning: {warning}");
    }
    settings
}

/// Guard identity for a routed model. Absent/empty/
/// `"default"` is scoped to the endpoint: the loaded
/// default for chat, embeddings, TTS, ASR, image and video
/// are different physical models, so they must queue
/// against each other, while repeats of the same endpoint
/// may overlap. Explicit ids are used as-is — note
/// `"default"` and the exact id of the same loaded model
/// are different identities and will queue (conservative;
/// use one spelling consistently).
fn guard_model_id(routed_model: Option<&str>, openai_path: &str) -> String {
    match routed_model.map(str::trim).filter(|m| !m.is_empty()) {
        Some(model) if model != "default" => model.to_string(),
        _ => format!("default@{openai_path}"),
    }
}

struct VideoLease {
    #[allow(dead_code)] // kept for diagnostics / future status surface
    model: String,
    expires: Instant,
}

#[derive(Default)]
struct GuardState {
    /// Model of the in-flight batch (permits + video
    /// leases); `None` iff `active == 0`.
    active_model: Option<String>,
    active: usize,
    /// Strict FIFO waiters `(id, model)`; consecutive
    /// same-model waiters form one batch granted together
    /// once the active batch drains.
    queue: VecDeque<(u64, String)>,
    next_id: u64,
    leases: HashMap<String, VideoLease>,
}

impl GuardState {
    /// Drop expired video leases (the per-lease timer also
    /// does this proactively so queued waiters wake even
    /// when nothing else arrives).
    fn sweep_expired_leases(&mut self) {
        let now = Instant::now();
        let before = self.leases.len();
        self.leases.retain(|_, lease| lease.expires > now);
        let expired = before - self.leases.len();
        if expired > 0 {
            self.active = self.active.saturating_sub(expired);
            if self.active == 0 {
                self.active_model = None;
            }
        }
    }

    fn release_one(&mut self) {
        self.active = self.active.saturating_sub(1);
        if self.active == 0 {
            self.active_model = None;
        }
    }
}

/// Per-upstream guard. Keyed by normalized base URL (a
/// trailing `/v1` is folded) so two routes pointing at the
/// same physical server share one guard.
struct UpstreamGuard {
    state: Mutex<GuardState>,
    notify: tokio::sync::Notify,
}

fn guard_for(base: &str) -> Arc<UpstreamGuard> {
    static REGISTRY: OnceLock<Mutex<HashMap<String, Arc<UpstreamGuard>>>> = OnceLock::new();
    let key = base.strip_suffix("/v1").unwrap_or(base).to_string();
    let registry = REGISTRY.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = registry.lock().unwrap();
    map.entry(key)
        .or_insert_with(|| {
            Arc::new(UpstreamGuard {
                state: Mutex::new(GuardState::default()),
                notify: tokio::sync::Notify::new(),
            })
        })
        .clone()
}

/// One in-flight slot. Dropping releases it; the permit is
/// moved into the response stream so streaming responses
/// hold the guard until the stream ends (or the client
/// disconnects).
struct GuardPermit {
    guard: Arc<UpstreamGuard>,
    model: String,
    armed: bool,
}

impl GuardPermit {
    /// Convert this permit into a video-job lease: the
    /// in-flight count is unchanged, ownership moves to
    /// the lease until poll-terminal / content / delete /
    /// expiry releases it. A zero lease duration registers
    /// nothing and the permit simply releases on drop.
    fn into_video_lease(mut self, job_id: &str, lease: Duration) {
        if lease.is_zero() {
            return;
        }
        let expires = Instant::now() + lease;
        {
            let mut state = self.guard.state.lock().unwrap();
            // A reused job id supersedes the old lease:
            // release its slot so the count cannot leak
            // (the old expiry timer checks `expires` and
            // will not release this newer lease).
            if state
                .leases
                .insert(
                    job_id.to_string(),
                    VideoLease {
                        model: self.model.clone(),
                        expires,
                    },
                )
                .is_some()
            {
                state.release_one();
            }
        }
        self.armed = false;
        eprintln!(
            "llm proxy model guard: video job {job_id} holds model {:?} lease for {}s",
            self.model,
            lease.as_secs()
        );
        // Proactive expiry: wake queued different-model
        // waiters even if no poll/content ever arrives.
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let guard = self.guard.clone();
            let job_id = job_id.to_string();
            handle.spawn(async move {
                tokio::time::sleep(lease).await;
                if guard.release_lease_if_expired(&job_id, expires) {
                    eprintln!(
                        "llm proxy model guard: video job {job_id} lease expired, model slot released"
                    );
                }
            });
        }
    }
}

impl Drop for GuardPermit {
    fn drop(&mut self) {
        if self.armed {
            self.guard.release_one();
        }
    }
}

/// Releases a video lease when dropped (attached to the
/// content-download stream). `disarm` when the download
/// did not actually succeed, so a premature content probe
/// cannot free the model slot early.
struct LeaseRelease {
    guard: Arc<UpstreamGuard>,
    job_id: String,
    armed: bool,
}

impl Drop for LeaseRelease {
    fn drop(&mut self) {
        if self.armed {
            self.guard.release_lease(&self.job_id);
        }
    }
}

/// Whatever holds a model slot for the life of a response
/// stream. Fields are held for their `Drop`, not read.
#[allow(dead_code)]
enum GuardHold {
    Permit(GuardPermit),
    LeaseRelease(LeaseRelease),
}

impl GuardHold {
    fn disarm_lease_release(&mut self) {
        if let GuardHold::LeaseRelease(release) = self {
            release.armed = false;
        }
    }
}

struct GuardTimeout {
    active_model: Option<String>,
}

/// Removes a queued waiter if the waiting future is
/// cancelled (client disconnect) or times out, then wakes
/// the queue — the next batch may now be grantable.
struct WaiterCleanup {
    guard: Arc<UpstreamGuard>,
    id: u64,
    armed: bool,
}

impl Drop for WaiterCleanup {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let removed = {
            let mut state = self.guard.state.lock().unwrap();
            let before = state.queue.len();
            state.queue.retain(|(id, _)| *id != self.id);
            state.queue.len() != before
        };
        if removed {
            self.guard.notify.notify_waiters();
        }
    }
}

impl UpstreamGuard {
    fn release_one(&self) {
        {
            let mut state = self.state.lock().unwrap();
            state.release_one();
        }
        self.notify.notify_waiters();
    }

    fn release_lease(&self, job_id: &str) -> bool {
        let released = {
            let mut state = self.state.lock().unwrap();
            if state.leases.remove(job_id).is_some() {
                state.release_one();
                true
            } else {
                false
            }
        };
        if released {
            self.notify.notify_waiters();
        }
        released
    }

    fn release_lease_if_expired(&self, job_id: &str, expires: Instant) -> bool {
        let released = {
            let mut state = self.state.lock().unwrap();
            // Only the lease this timer was armed for; a
            // re-registered job id keeps its newer lease.
            if state
                .leases
                .get(job_id)
                .is_some_and(|lease| lease.expires == expires)
            {
                state.leases.remove(job_id);
                state.release_one();
                true
            } else {
                false
            }
        };
        if released {
            self.notify.notify_waiters();
        }
        released
    }

    fn has_lease(&self, job_id: &str) -> bool {
        let mut state = self.state.lock().unwrap();
        state.sweep_expired_leases();
        state.leases.contains_key(job_id)
    }

    /// Acquire a slot for `model`, queueing FIFO behind a
    /// different in-flight/queued model batch until it
    /// drains or `wait_timeout` elapses.
    async fn acquire(
        self: &Arc<Self>,
        model: &str,
        wait_timeout: Duration,
    ) -> Result<GuardPermit, GuardTimeout> {
        let waiter_id = {
            let mut state = self.state.lock().unwrap();
            state.sweep_expired_leases();
            let grantable = state.queue.is_empty()
                && (state.active == 0 || state.active_model.as_deref() == Some(model));
            if grantable {
                state.active += 1;
                state.active_model = Some(model.to_string());
                return Ok(GuardPermit {
                    guard: self.clone(),
                    model: model.to_string(),
                    armed: true,
                });
            }
            if wait_timeout.is_zero() {
                return Err(GuardTimeout {
                    active_model: state.active_model.clone(),
                });
            }
            state.next_id += 1;
            let id = state.next_id;
            state.queue.push_back((id, model.to_string()));
            id
        };
        eprintln!(
            "llm proxy model guard: model {model:?} queued behind in-flight/queued batch (wait budget {}s)",
            wait_timeout.as_secs()
        );
        let mut cleanup = WaiterCleanup {
            guard: self.clone(),
            id: waiter_id,
            armed: true,
        };
        let deadline = tokio::time::Instant::now() + wait_timeout;
        loop {
            // Register for wakeups before checking, so a
            // release between check and await is not lost.
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut state = self.state.lock().unwrap();
                state.sweep_expired_leases();
                // Grantable when the active batch is mine or
                // drained, and no different-model waiter is
                // ahead of me (strict FIFO by model batch:
                // same-model waiters ahead are my batch).
                let blocked_ahead = state
                    .queue
                    .iter()
                    .take_while(|(id, _)| *id != waiter_id)
                    .any(|(_, queued_model)| queued_model != model);
                let active_ok = state.active == 0 || state.active_model.as_deref() == Some(model);
                if active_ok && !blocked_ahead {
                    state.queue.retain(|(id, _)| *id != waiter_id);
                    state.active += 1;
                    state.active_model = Some(model.to_string());
                    cleanup.armed = false;
                    drop(state);
                    // Wake batch-mates behind me.
                    self.notify.notify_waiters();
                    return Ok(GuardPermit {
                        guard: self.clone(),
                        model: model.to_string(),
                        armed: true,
                    });
                }
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                let active_model = {
                    let state = self.state.lock().unwrap();
                    state.active_model.clone()
                };
                // cleanup drop removes the waiter + wakes queue.
                return Err(GuardTimeout { active_model });
            }
        }
    }
}

/// Terminal async-video statuses that release the lease.
fn video_status_terminal(status: Option<&str>) -> bool {
    matches!(
        status.map(str::trim),
        Some("completed" | "failed" | "cancelled" | "canceled")
    )
}

/// Send one request upstream; `Err` is the honest 502
/// response to return to the caller.
async fn send_upstream(
    upstream: &Upstream,
    method: Method,
    openai_path: &str,
    query: Option<&str>,
    headers: &HeaderMap,
    body: Bytes,
) -> Result<reqwest::Response, Response> {
    let mut url = upstream_url(&upstream.base, openai_path);
    if let Some(q) = query.filter(|q| !q.is_empty()) {
        url.push('?');
        url.push_str(q);
    }
    let mut req = client().request(
        reqwest::Method::from_bytes(method.as_str().as_bytes()).unwrap_or(reqwest::Method::POST),
        &url,
    );
    for (name, value) in forward_headers(headers) {
        req = req.header(name, value);
    }
    if let Some(key) = upstream_key(upstream) {
        req = req.bearer_auth(key);
    }
    if !body.is_empty() {
        req = req.body(body);
    }
    match tokio::time::timeout(read_timeout(), req.send()).await {
        Ok(Ok(resp)) => Ok(resp),
        Ok(Err(e)) => {
            let kind = if e.is_connect() {
                "could not connect to"
            } else if e.is_timeout() {
                "timed out connecting to"
            } else {
                "request to"
            };
            Err(openai_error(
                StatusCode::BAD_GATEWAY,
                &format!(
                    "LLM proxy {kind} upstream {} ({}) — is the local model server running?",
                    upstream.base,
                    upstream.name.as_deref().unwrap_or("default")
                ),
                "llm_proxy_upstream_down",
            ))
        }
        Err(_) => Err(openai_error(
            StatusCode::BAD_GATEWAY,
            &format!(
                "LLM proxy timed out waiting for upstream {} response headers",
                upstream.base
            ),
            "llm_proxy_upstream_timeout",
        )),
    }
}

/// Stream an upstream response back, preserving status and
/// end-to-end headers. `hold` (model-guard permit / video
/// lease release) rides the stream state, so the model
/// slot is held until the stream ends or the client
/// disconnects — streaming chat included. A lease release
/// is disarmed on a non-success status (a premature
/// content probe must not free the slot); a permit on an
/// error response still releases at stream end.
async fn forward(
    upstream: &Upstream,
    method: Method,
    openai_path: &str,
    query: Option<&str>,
    headers: &HeaderMap,
    body: Bytes,
    mut hold: Option<GuardHold>,
) -> Response {
    let resp = match send_upstream(upstream, method, openai_path, query, headers, body).await {
        Ok(resp) => resp,
        // hold drops here: upstream never started the work.
        Err(resp) => return resp,
    };
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    if !status.is_success() {
        if let Some(hold) = hold.as_mut() {
            hold.disarm_lease_release();
        }
    }
    let mut builder = Response::builder().status(status);
    for (name, value) in resp.headers() {
        if !is_hop_by_hop(name) {
            builder = builder.header(name, value);
        }
    }
    // Chunked passthrough with an idle timeout per chunk: a
    // stalled upstream ends the stream instead of hanging
    // the client (and the tunnel) forever.
    let idle = read_timeout();
    let stream = futures_util::stream::unfold(
        (resp.bytes_stream(), idle, hold),
        |(mut stream, idle, hold)| async move {
            match tokio::time::timeout(idle, stream.next()).await {
                Ok(Some(Ok(chunk))) => {
                    Some((Ok::<Bytes, std::io::Error>(chunk), (stream, idle, hold)))
                }
                Ok(Some(Err(e))) => Some((
                    Err(std::io::Error::other(e.to_string())),
                    (stream, idle, hold),
                )),
                Ok(None) => None,
                Err(_) => Some((
                    Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "llm proxy upstream stream idle timeout",
                    )),
                    (stream, idle, hold),
                )),
            }
        },
    );
    builder.body(Body::from_stream(stream)).unwrap_or_else(|_| {
        openai_error(
            StatusCode::BAD_GATEWAY,
            "proxy response build failed",
            "llm_proxy_error",
        )
    })
}

struct BufferedResponse {
    status: StatusCode,
    headers: Vec<(HeaderName, HeaderValue)>,
    body: Bytes,
}

impl BufferedResponse {
    fn into_response(self) -> Response {
        let mut builder = Response::builder().status(self.status);
        for (name, value) in self.headers {
            builder = builder.header(name, value);
        }
        builder.body(Body::from(self.body)).unwrap_or_else(|_| {
            openai_error(
                StatusCode::BAD_GATEWAY,
                "proxy response build failed",
                "llm_proxy_error",
            )
        })
    }
}

/// Buffered variant for responses the proxy must inspect
/// (video create job id/status, video poll status, video
/// delete): small JSON by contract, still capped.
async fn forward_buffered(
    upstream: &Upstream,
    method: Method,
    openai_path: &str,
    query: Option<&str>,
    headers: &HeaderMap,
    body: Bytes,
) -> Result<BufferedResponse, Response> {
    let resp = send_upstream(upstream, method, openai_path, query, headers, body).await?;
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let headers: Vec<(HeaderName, HeaderValue)> = resp
        .headers()
        .iter()
        .filter(|(name, _)| !is_hop_by_hop(name))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    let mut stream = resp.bytes_stream();
    let mut buf = Vec::new();
    loop {
        match tokio::time::timeout(read_timeout(), stream.next()).await {
            Ok(Some(Ok(chunk))) => {
                buf.extend_from_slice(&chunk);
                if buf.len() > MAX_MEDIA_BODY_BYTES {
                    return Err(openai_error(
                        StatusCode::BAD_GATEWAY,
                        "LLM proxy buffered upstream response exceeds cap",
                        "llm_proxy_upstream_too_large",
                    ));
                }
            }
            Ok(Some(Err(e))) => {
                return Err(openai_error(
                    StatusCode::BAD_GATEWAY,
                    &format!("LLM proxy upstream response failed: {e}"),
                    "llm_proxy_upstream_down",
                ));
            }
            Ok(None) => break,
            Err(_) => {
                return Err(openai_error(
                    StatusCode::BAD_GATEWAY,
                    "LLM proxy timed out reading upstream response",
                    "llm_proxy_upstream_timeout",
                ));
            }
        }
    }
    Ok(BufferedResponse {
        status,
        headers,
        body: Bytes::from(buf),
    })
}

/// Shared handler for the POST endpoints.
async fn proxy_post(
    openai_path: &str,
    uri: OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !crate::acp_proxy::proxy_enabled() {
        return proxy_disabled();
    }
    if body.len() > max_body_bytes_for(openai_path) {
        return openai_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            &format!(
                "request body exceeds LLM proxy cap of {} bytes",
                max_body_bytes_for(openai_path)
            ),
            "llm_proxy_body_too_large",
        );
    }
    let cfg = match load_config() {
        Ok(cfg) => cfg,
        Err(e) => return openai_error(StatusCode::INTERNAL_SERVER_ERROR, &e, "llm_proxy_config"),
    };
    proxy_post_inner(
        &cfg,
        &guard_settings(),
        openai_path,
        uri.query(),
        headers,
        body,
    )
    .await
}

/// POST core with explicit config/settings (stub-testable
/// without env races). Every POST endpoint is guarded:
/// each names (or defaults) a model the upstream may have
/// to load.
async fn proxy_post_inner(
    cfg: &ProxyConfig,
    settings: &GuardSettings,
    openai_path: &str,
    query: Option<&str>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let is_multipart = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("multipart/form-data"));
    let model = if is_multipart {
        multipart_model(&body)
    } else {
        json_model(&body)
    };
    let (upstream, routed_model) = match route_model(cfg, model.as_deref()) {
        Ok(pair) => pair,
        Err(e) => return openai_error(StatusCode::BAD_REQUEST, &e, "llm_proxy_no_route"),
    };
    let body = match (&model, &routed_model) {
        (Some(old), Some(new)) if old != new => {
            if is_multipart {
                rewrite_multipart_model(body, old, new)
            } else {
                rewrite_json_model(body, new)
            }
        }
        _ => body,
    };
    let guard_model = guard_model_id(routed_model.as_deref(), openai_path);
    let permit = if settings.enabled {
        match guard_for(&upstream.base)
            .acquire(&guard_model, settings.wait_timeout)
            .await
        {
            Ok(permit) => Some(permit),
            Err(timeout) => {
                eprintln!(
                    "llm proxy model guard: model {guard_model:?} timed out after {}s waiting for upstream {} (active {:?})",
                    settings.wait_timeout.as_secs(),
                    upstream.base,
                    timeout.active_model
                );
                let mut resp = openai_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    &format!(
                        "LLM proxy model guard: timed out after {}s waiting for upstream {} to finish model {:?} before switching to {:?}; retry later, or set RAXOR_LLM_PROXY_MODEL_GUARD=off if this upstream can switch models safely",
                        settings.wait_timeout.as_secs(),
                        upstream.base,
                        timeout.active_model.as_deref().unwrap_or("(queued batch)"),
                        guard_model
                    ),
                    "llm_proxy_model_guard_timeout",
                );
                resp.headers_mut()
                    .insert(header::RETRY_AFTER, HeaderValue::from_static("30"));
                return resp;
            }
        }
    } else {
        None
    };
    // Async video create: buffer the (small JSON) response
    // so a created job can hold the model slot as a lease
    // until poll-terminal / content / delete / expiry —
    // the render continues upstream after this response.
    let is_video_create = matches!(openai_path, "videos" | "videos/generations");
    if is_video_create {
        if let Some(permit) = permit {
            return match forward_buffered(
                upstream,
                Method::POST,
                openai_path,
                query,
                &headers,
                body,
            )
            .await
            {
                Ok(buffered) => {
                    let parsed = serde_json::from_slice::<Value>(&buffered.body).ok();
                    let job_id = parsed
                        .as_ref()
                        .and_then(|v| v["id"].as_str())
                        .map(str::to_string);
                    let status = parsed
                        .as_ref()
                        .and_then(|v| v["status"].as_str().map(str::to_string));
                    if buffered.status.is_success() && !video_status_terminal(status.as_deref()) {
                        match job_id {
                            Some(job_id) => {
                                permit.into_video_lease(&job_id, settings.video_lease)
                            }
                            // No job id to lease against: the
                            // permit releases on drop. Logged,
                            // never silently assumed async-safe.
                            None => eprintln!(
                                "llm proxy model guard: video create on {} returned no job id; model slot not leased",
                                upstream.base
                            ),
                        }
                    }
                    buffered.into_response()
                }
                // permit drops: no job was created.
                Err(resp) => resp,
            };
        }
    }
    forward(
        upstream,
        Method::POST,
        openai_path,
        query,
        &headers,
        body,
        permit.map(GuardHold::Permit),
    )
    .await
}

pub async fn chat_completions(uri: OriginalUri, headers: HeaderMap, body: Bytes) -> Response {
    proxy_post("chat/completions", uri, headers, body).await
}

pub async fn embeddings(uri: OriginalUri, headers: HeaderMap, body: Bytes) -> Response {
    proxy_post("embeddings", uri, headers, body).await
}

pub async fn audio_speech(uri: OriginalUri, headers: HeaderMap, body: Bytes) -> Response {
    proxy_post("audio/speech", uri, headers, body).await
}

pub async fn audio_transcriptions(uri: OriginalUri, headers: HeaderMap, body: Bytes) -> Response {
    proxy_post("audio/transcriptions", uri, headers, body).await
}

pub async fn images_generations(uri: OriginalUri, headers: HeaderMap, body: Bytes) -> Response {
    proxy_post("images/generations", uri, headers, body).await
}

pub async fn completions(uri: OriginalUri, headers: HeaderMap, body: Bytes) -> Response {
    proxy_post("completions", uri, headers, body).await
}
pub async fn decisions(uri: OriginalUri, headers: HeaderMap, body: Bytes) -> Response {
    proxy_post("decisions", uri, headers, body).await
}
pub async fn rerank(uri: OriginalUri, headers: HeaderMap, body: Bytes) -> Response {
    proxy_post("rerank", uri, headers, body).await
}
pub async fn audio_generate(uri: OriginalUri, headers: HeaderMap, body: Bytes) -> Response {
    proxy_post("audio/generate", uri, headers, body).await
}
pub async fn audio_translations(uri: OriginalUri, headers: HeaderMap, body: Bytes) -> Response {
    proxy_post("audio/translations", uri, headers, body).await
}
pub async fn images_edits(uri: OriginalUri, headers: HeaderMap, body: Bytes) -> Response {
    proxy_post("images/edits", uri, headers, body).await
}
pub async fn images_variations(uri: OriginalUri, headers: HeaderMap, body: Bytes) -> Response {
    proxy_post("images/variations", uri, headers, body).await
}
pub async fn videos(uri: OriginalUri, headers: HeaderMap, body: Bytes) -> Response {
    proxy_post("videos", uri, headers, body).await
}
pub async fn videos_generations(uri: OriginalUri, headers: HeaderMap, body: Bytes) -> Response {
    proxy_post("videos/generations", uri, headers, body).await
}

/// Percent-encode one path segment (model/job ids contain
/// `/`, which must reach upstream as `%2F` in a single
/// segment, matching Unsloth's `GET /v1/models/{model_id}`).
pub fn encode_segment(raw: &str) -> String {
    let mut out = String::new();
    for b in raw.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Split `?upstream=name&rest` routing hint for id-addressed
/// GET/DELETE (video jobs carry no model field to route on).
fn upstream_hint(query: Option<&str>) -> (Option<String>, Option<String>) {
    let mut name = None;
    let mut rest: Vec<&str> = Vec::new();
    for part in query
        .unwrap_or_default()
        .split('&')
        .filter(|p| !p.is_empty())
    {
        match part.strip_prefix("upstream=") {
            Some(v) if name.is_none() => name = Some(v.to_string()),
            _ => rest.push(part),
        }
    }
    (
        name,
        if rest.is_empty() {
            None
        } else {
            Some(rest.join("&"))
        },
    )
}

/// What an id-addressed request means for the model
/// guard. None of these queue (they load no model, and
/// poll is how a video lease releases); they only release
/// leases as a side effect.
enum IdKind {
    Poll(String),
    Content(String),
    Delete(String),
}

async fn proxy_id(
    method: Method,
    openai_path: String,
    uri: OriginalUri,
    headers: HeaderMap,
    kind: IdKind,
) -> Response {
    if !crate::acp_proxy::proxy_enabled() {
        return proxy_disabled();
    }
    let cfg = match load_config() {
        Ok(cfg) => cfg,
        Err(e) => return openai_error(StatusCode::INTERNAL_SERVER_ERROR, &e, "llm_proxy_config"),
    };
    let (hint, query) = upstream_hint(uri.query());
    proxy_id_inner(&cfg, method, &openai_path, hint, query, headers, kind).await
}

async fn proxy_id_inner(
    cfg: &ProxyConfig,
    method: Method,
    openai_path: &str,
    hint: Option<String>,
    query: Option<String>,
    headers: HeaderMap,
    kind: IdKind,
) -> Response {
    let upstream = match &hint {
        Some(name) => match cfg.named(name) {
            Some(up) => up,
            None => {
                return openai_error(
                    StatusCode::BAD_REQUEST,
                    &format!("unknown LLM proxy upstream {name:?}"),
                    "llm_proxy_no_route",
                )
            }
        },
        None => match &cfg.default {
            Some(up) => up,
            None => {
                return openai_error(
                    StatusCode::BAD_REQUEST,
                    "no default LLM upstream; add ?upstream=<route-name>",
                    "llm_proxy_no_route",
                )
            }
        },
    };
    match kind {
        // Poll: buffered so a terminal status releases the
        // lease before the caller (and queued models) move
        // on. Non-terminal / non-JSON keeps the lease.
        IdKind::Poll(job_id) => {
            match forward_buffered(
                upstream,
                method,
                openai_path,
                query.as_deref(),
                &headers,
                Bytes::new(),
            )
            .await
            {
                Ok(buffered) => {
                    let status = serde_json::from_slice::<Value>(&buffered.body)
                        .ok()
                        .and_then(|v| v["status"].as_str().map(str::to_string));
                    if buffered.status.is_success()
                        && video_status_terminal(status.as_deref())
                        && guard_for(&upstream.base).release_lease(&job_id)
                    {
                        eprintln!(
                            "llm proxy model guard: video job {job_id} poll terminal ({:?}), model slot released",
                            status.as_deref().unwrap_or("")
                        );
                    }
                    buffered.into_response()
                }
                Err(resp) => resp,
            }
        }
        // Content download releases the lease when the
        // download stream ends (disarmed if the download
        // itself fails, e.g. job not ready yet).
        IdKind::Content(job_id) => {
            let guard = guard_for(&upstream.base);
            let hold = guard.has_lease(&job_id).then(|| {
                GuardHold::LeaseRelease(LeaseRelease {
                    guard,
                    job_id,
                    armed: true,
                })
            });
            forward(
                upstream,
                method,
                openai_path,
                query.as_deref(),
                &headers,
                Bytes::new(),
                hold,
            )
            .await
        }
        IdKind::Delete(job_id) => {
            match forward_buffered(
                upstream,
                method,
                openai_path,
                query.as_deref(),
                &headers,
                Bytes::new(),
            )
            .await
            {
                Ok(buffered) => {
                    if (buffered.status.is_success() || buffered.status == StatusCode::NOT_FOUND)
                        && guard_for(&upstream.base).release_lease(&job_id)
                    {
                        eprintln!(
                            "llm proxy model guard: video job {job_id} deleted, model slot released"
                        );
                    }
                    buffered.into_response()
                }
                Err(resp) => resp,
            }
        }
    }
}

/// `GET /v1/models/{id}`: id may be `default`, an exact HF
/// id with slashes (URL-encoded by caller, decoded by axum
/// wildcard), or `route-name/<id>` for a named upstream.
pub async fn model_detail(
    axum::extract::Path(id): axum::extract::Path<String>,
    uri: OriginalUri,
    headers: HeaderMap,
) -> Response {
    if !crate::acp_proxy::proxy_enabled() {
        return proxy_disabled();
    }
    let cfg = match load_config() {
        Ok(cfg) => cfg,
        Err(e) => return openai_error(StatusCode::INTERNAL_SERVER_ERROR, &e, "llm_proxy_config"),
    };
    let (upstream, routed) = match route_model(&cfg, Some(&id)) {
        Ok((up, Some(m))) => (up, m),
        Ok((up, None)) => (up, id.clone()),
        Err(e) => return openai_error(StatusCode::BAD_REQUEST, &e, "llm_proxy_no_route"),
    };
    // Model detail loads nothing: no guard (like the list).
    forward(
        upstream,
        Method::GET,
        &format!("models/{}", encode_segment(&routed)),
        uri.query(),
        &headers,
        Bytes::new(),
        None,
    )
    .await
}

pub async fn video_detail(
    axum::extract::Path(id): axum::extract::Path<String>,
    uri: OriginalUri,
    headers: HeaderMap,
) -> Response {
    proxy_id(
        Method::GET,
        format!("videos/{}", encode_segment(&id)),
        uri,
        headers,
        IdKind::Poll(id),
    )
    .await
}

pub async fn video_delete(
    axum::extract::Path(id): axum::extract::Path<String>,
    uri: OriginalUri,
    headers: HeaderMap,
) -> Response {
    proxy_id(
        Method::DELETE,
        format!("videos/{}", encode_segment(&id)),
        uri,
        headers,
        IdKind::Delete(id),
    )
    .await
}

pub async fn video_content(
    axum::extract::Path(id): axum::extract::Path<String>,
    uri: OriginalUri,
    headers: HeaderMap,
) -> Response {
    proxy_id(
        Method::GET,
        format!("videos/{}/content", encode_segment(&id)),
        uri,
        headers,
        IdKind::Content(id),
    )
    .await
}

/// Parse `output_modalities` values (comma-separated and/or
/// repeated) from a query string.
pub fn parse_modalities(query: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in query.unwrap_or_default().split('&') {
        if let Some(v) = part.strip_prefix("output_modalities=") {
            for m in v.split(',').map(str::trim).filter(|m| !m.is_empty()) {
                let m = m.to_ascii_lowercase();
                if !out.contains(&m) {
                    out.push(m);
                }
            }
        }
    }
    out
}

/// `GET /v1/models`: aggregate every upstream, prefixing
/// named-route model ids with `name/` so clients can route
/// back. Explicit `?output_modalities=X` passes through to
/// each upstream. Without it, discovery asks the default
/// (text/chat) list plus each `DISCOVERY_MODALITIES` list,
/// dedupes by id, and annotates `raxor_output_modalities`
/// — a modality whose list is identical to the default
/// list is treated as "filter unsupported upstream" and
/// not annotated (generic OpenAI servers ignore the query).
/// One upstream/modality down degrades to a partial list
/// (`x-raxor-llm-proxy-errors` count); all down is 502.
pub async fn models(uri: OriginalUri, headers: HeaderMap) -> Response {
    if !crate::acp_proxy::proxy_enabled() {
        return proxy_disabled();
    }
    let cfg = match load_config() {
        Ok(cfg) => cfg,
        Err(e) => return openai_error(StatusCode::INTERNAL_SERVER_ERROR, &e, "llm_proxy_config"),
    };
    let _ = &headers; // caller headers (incl. RAXOR key) never forwarded
    let requested = parse_modalities(uri.query());
    // (modality label, query) probes per upstream.
    let probes: Vec<(Option<String>, Option<String>)> = if requested.is_empty() {
        let mut v: Vec<(Option<String>, Option<String>)> = vec![(Some("text".into()), None)];
        for m in DISCOVERY_MODALITIES {
            v.push((Some(m.to_string()), Some(format!("output_modalities={m}"))));
        }
        v
    } else {
        requested
            .iter()
            .map(|m| (Some(m.clone()), Some(format!("output_modalities={m}"))))
            .collect()
    };
    let mut data: Vec<Value> = Vec::new();
    let mut index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut errors = 0usize;
    let mut last_error = String::new();
    for upstream in cfg.all() {
        let mut default_ids: Option<Vec<String>> = None;
        for (modality, query) in &probes {
            let mut url = upstream_url(&upstream.base, "models");
            if let Some(q) = query {
                url.push('?');
                url.push_str(q);
            }
            let mut req = client()
                .get(&url)
                .header(header::ACCEPT, "application/json");
            if let Some(key) = upstream_key(upstream) {
                req = req.bearer_auth(key);
            }
            let fetched = async {
                let resp = req.send().await.map_err(|e| e.to_string())?;
                let status = resp.status();
                let text = resp.text().await.map_err(|e| e.to_string())?;
                if !status.is_success() {
                    return Err(format!("upstream {} returned HTTP {status}", upstream.base));
                }
                serde_json::from_str::<Value>(&text).map_err(|e| {
                    format!("upstream {} returned non-JSON models: {e}", upstream.base)
                })
            };
            match tokio::time::timeout(read_timeout(), fetched).await {
                Ok(Ok(v)) => {
                    let items = v["data"].as_array().cloned().unwrap_or_default();
                    let raw_ids: Vec<String> = items
                        .iter()
                        .filter_map(|i| i["id"].as_str().map(str::to_string))
                        .collect();
                    // Filter unsupported: modality list identical
                    // to default list => do not annotate/merge.
                    if query.is_some()
                        && requested.is_empty()
                        && default_ids.as_deref() == Some(raw_ids.as_slice())
                    {
                        continue;
                    }
                    if query.is_none() {
                        default_ids = Some(raw_ids);
                    }
                    for mut item in items {
                        let Some(raw_id) = item["id"].as_str().map(str::to_string) else {
                            continue;
                        };
                        let id = match &upstream.name {
                            Some(name) if !raw_id.starts_with(&format!("{name}/")) => {
                                format!("{name}/{raw_id}")
                            }
                            _ => raw_id,
                        };
                        item["id"] = json!(id);
                        match index.get(&id) {
                            Some(&at) => {
                                if let Some(m) = modality {
                                    let arr = data[at]["raxor_output_modalities"]
                                        .as_array()
                                        .cloned()
                                        .unwrap_or_default();
                                    if !arr.iter().any(|x| x.as_str() == Some(m)) {
                                        let mut arr = arr;
                                        arr.push(json!(m));
                                        data[at]["raxor_output_modalities"] = json!(arr);
                                    }
                                }
                                // Fresher metadata (loaded/status) wins.
                                for k in ["loaded", "status"] {
                                    if !item[k].is_null() {
                                        data[at][k] = item[k].clone();
                                    }
                                }
                            }
                            None => {
                                if let Some(m) = modality {
                                    item["raxor_output_modalities"] = json!([m]);
                                }
                                index.insert(id, data.len());
                                data.push(item);
                            }
                        }
                    }
                }
                Ok(Err(e)) => {
                    errors += 1;
                    last_error = e;
                }
                Err(_) => {
                    errors += 1;
                    last_error = format!("upstream {} timed out", upstream.base);
                }
            }
        }
    }
    if data.is_empty() && errors > 0 {
        return openai_error(
            StatusCode::BAD_GATEWAY,
            &format!("LLM proxy could not list models: {last_error} — is the local model server running?"),
            "llm_proxy_upstream_down",
        );
    }
    let mut resp = Json(json!({"object": "list", "data": data})).into_response();
    if errors > 0 {
        resp.headers_mut().insert(
            "x-raxor-llm-proxy-errors",
            HeaderValue::from_str(&errors.to_string()).unwrap(),
        );
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_args_parse() {
        let args: Vec<String> = [
            "raxor-server",
            "--proxy",
            "--llm-url",
            "http://127.0.0.1:8888",
            "--llm=ollama=http://127.0.0.1:11434/v1",
            "--llm",
            "lmstudio=http://127.0.0.1:1234",
            "--llm",
            "Bad Name=http://x",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let parsed = parse_llm_cli_args(&args);
        assert_eq!(parsed.url.as_deref(), Some("http://127.0.0.1:8888"));
        assert_eq!(
            parsed.routes,
            vec![
                ("ollama".into(), "http://127.0.0.1:11434/v1".into()),
                ("lmstudio".into(), "http://127.0.0.1:1234".into()),
            ]
        );
        assert_eq!(parsed.invalid.len(), 1);
        let args: Vec<String> = [
            "raxor-server",
            "--llm-key",
            "env:UNSLOTH_TOKEN",
            "--llm-key=ollama=env:OLLAMA_KEY",
            "--llm-key",
            "sk-literal=with=equals",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let parsed = parse_llm_cli_args(&args);
        assert_eq!(
            parsed.keys,
            vec![
                (None, "env:UNSLOTH_TOKEN".to_string()),
                (Some("ollama".into()), "env:OLLAMA_KEY".to_string()),
                (None, "sk-literal=with=equals".to_string()),
            ]
        );
        // Debug must never leak a key spec.
        assert!(!format!("{parsed:?}").contains("sk-literal"));
        assert!(!format!("{parsed:?}").contains("UNSLOTH_TOKEN"));
    }

    #[test]
    fn key_spec_resolution() {
        let lookup = |v: &str| match v {
            "UNSLOTH_TOKEN" => Some("sk-unsloth".to_string()),
            _ => None,
        };
        assert_eq!(
            resolve_key_spec("env:UNSLOTH_TOKEN", lookup).unwrap(),
            "sk-unsloth"
        );
        assert_eq!(resolve_key_spec("sk-lit", lookup).unwrap(), "sk-lit");
        let err = resolve_key_spec("env:MISSING_TOKEN", lookup).unwrap_err();
        assert!(err.contains("MISSING_TOKEN"), "{err}");
        assert!(resolve_key_spec("env:bad-name", lookup).is_err());
        assert!(resolve_key_spec("  ", lookup).is_err());
    }

    #[test]
    fn base_normalization_and_urls() {
        assert_eq!(
            normalize_base("http://127.0.0.1:8888/").unwrap(),
            "http://127.0.0.1:8888"
        );
        assert_eq!(
            upstream_url("http://127.0.0.1:8888", "chat/completions"),
            "http://127.0.0.1:8888/v1/chat/completions"
        );
        assert_eq!(
            upstream_url("http://127.0.0.1:8888/v1", "chat/completions"),
            "http://127.0.0.1:8888/v1/chat/completions"
        );
        assert_eq!(
            upstream_url("https://example.com/prefix", "models"),
            "https://example.com/prefix/v1/models"
        );
        assert!(normalize_base("http://user:pass@127.0.0.1:8888").is_err());
        assert!(normalize_base("ftp://127.0.0.1").is_err());
        assert_eq!(
            normalize_base("http://[::1]:8888/v1/").unwrap(),
            "http://[::1]:8888/v1"
        );
    }

    #[test]
    fn config_defaults_and_routing() {
        // Nothing configured: implicit Unsloth default.
        let cfg = config_from_env(None, None).unwrap();
        assert_eq!(cfg.default.as_ref().unwrap().base, DEFAULT_LLM_URL);
        // Named only: no implicit default.
        let cfg = config_from_env(None, Some("ollama=http://127.0.0.1:11434")).unwrap();
        assert!(cfg.default.is_none());
        let (up, model) = route_model(&cfg, Some("ollama/llama3")).unwrap();
        assert_eq!(up.name.as_deref(), Some("ollama"));
        assert_eq!(model.as_deref(), Some("llama3"));
        assert!(route_model(&cfg, Some("llama3")).is_err());
        // Default + named: slashy model ids stay on default.
        let cfg = config_from_env(
            Some("http://127.0.0.1:8888"),
            Some("ollama=http://127.0.0.1:11434\nlm=http://127.0.0.1:1234/v1"),
        )
        .unwrap();
        let (up, model) = route_model(&cfg, Some("unsloth/Qwen4-35B-A3B-GGUF")).unwrap();
        assert!(up.name.is_none());
        assert_eq!(model.as_deref(), Some("unsloth/Qwen4-35B-A3B-GGUF"));
        let (up, model) = route_model(&cfg, Some("lm/some/model")).unwrap();
        assert_eq!(up.name.as_deref(), Some("lm"));
        assert_eq!(model.as_deref(), Some("some/model"));
        assert!(config_from_env(None, Some("ollama=http://a\nollama=http://b")).is_err());
    }

    #[test]
    fn multipart_model_extract_and_rewrite() {
        let body = Bytes::from(
            "--BOUNDARY\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nollama/whisper-1\r\n--BOUNDARY\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\nContent-Type: audio/wav\r\n\r\nRIFFdata\r\n--BOUNDARY--\r\n",
        );
        assert_eq!(multipart_model(&body).as_deref(), Some("ollama/whisper-1"));
        let out = rewrite_multipart_model(body, "ollama/whisper-1", "whisper-1");
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("\r\n\r\nwhisper-1\r\n"), "{text}");
        assert!(text.contains("RIFFdata"));
    }
    #[test]
    fn modality_parse_and_segment_encode() {
        assert_eq!(
            parse_modalities(Some("output_modalities=image,audio&x=1")),
            vec!["image", "audio"]
        );
        assert_eq!(
            parse_modalities(Some("output_modalities=video&output_modalities=video")),
            vec!["video"]
        );
        assert!(parse_modalities(None).is_empty());
        assert_eq!(
            encode_segment("unsloth/Qwen4-35B-A3B-GGUF"),
            "unsloth%2FQwen4-35B-A3B-GGUF"
        );
        assert_eq!(encode_segment("default"), "default");
        assert_eq!(
            upstream_hint(Some("upstream=ollama&foo=bar")),
            (Some("ollama".into()), Some("foo=bar".into()))
        );
        assert!(max_body_bytes_for("videos") > max_body_bytes_for("chat/completions"));
    }

    #[test]
    fn guard_settings_and_model_identity() {
        let (settings, warning) = guard_settings_from_env(None, None, None);
        assert!(settings.enabled);
        assert_eq!(settings.wait_timeout, Duration::from_secs(600));
        assert_eq!(settings.video_lease, Duration::from_secs(1800));
        assert!(warning.is_none());
        let (settings, _) = guard_settings_from_env(Some("off"), Some("5"), Some("60"));
        assert!(!settings.enabled);
        assert_eq!(settings.wait_timeout, Duration::from_secs(5));
        assert_eq!(settings.video_lease, Duration::from_secs(60));
        // Unknown mode: safe default stays on, with warning.
        let (settings, warning) = guard_settings_from_env(Some("banana"), Some("x"), None);
        assert!(settings.enabled);
        assert_eq!(settings.wait_timeout, Duration::from_secs(600));
        assert!(warning.is_some());
        // Explicit ids as-is; default/absent scoped per
        // endpoint so modality defaults queue vs each other.
        assert_eq!(
            guard_model_id(Some("unsloth/Qwen"), "chat/completions"),
            "unsloth/Qwen"
        );
        assert_eq!(
            guard_model_id(Some("default"), "chat/completions"),
            "default@chat/completions"
        );
        assert_eq!(guard_model_id(None, "embeddings"), "default@embeddings");
        assert_ne!(
            guard_model_id(Some("default"), "audio/speech"),
            guard_model_id(Some("default"), "audio/transcriptions")
        );
        assert!(video_status_terminal(Some("completed")));
        assert!(video_status_terminal(Some("failed")));
        assert!(!video_status_terminal(Some("in_progress")));
        assert!(!video_status_terminal(None));
    }

    // ---- model-guard stub-upstream tests ----
    // Each test gets its own stub port, hence its own
    // per-upstream guard (keyed by base URL); settings are
    // passed explicitly, so no env races between tests.

    #[derive(Default)]
    struct StubState {
        events: Mutex<Vec<String>>,
        active: Mutex<usize>,
        max_active: Mutex<usize>,
        poll_status: Mutex<String>,
        video_seq: Mutex<usize>,
    }

    impl StubState {
        fn record(&self, event: String) {
            self.events.lock().unwrap().push(event);
        }
        fn events(&self) -> Vec<String> {
            self.events.lock().unwrap().clone()
        }
        fn starts(&self) -> Vec<String> {
            self.events()
                .into_iter()
                .filter(|e| e.starts_with("start:"))
                .collect()
        }
        fn max_active(&self) -> usize {
            *self.max_active.lock().unwrap()
        }
    }

    async fn stub_work(state: &StubState, label: &str, delay_ms: u64) {
        state.record(format!("start:{label}"));
        {
            let mut active = state.active.lock().unwrap();
            *active += 1;
            let mut max = state.max_active.lock().unwrap();
            *max = (*max).max(*active);
        }
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        *state.active.lock().unwrap() -= 1;
        state.record(format!("end:{label}"));
    }

    async fn spawn_stub() -> (String, Arc<StubState>) {
        use axum::extract::{Path, State};
        use axum::routing::{get, post};
        let state = Arc::new(StubState {
            poll_status: Mutex::new("in_progress".to_string()),
            ..Default::default()
        });
        let app = axum::Router::new()
            .route(
                "/v1/chat/completions",
                post(
                    |State(state): State<Arc<StubState>>, Json(body): Json<Value>| async move {
                        let model = body["model"].as_str().unwrap_or("?").to_string();
                        if body["stream"].as_bool() == Some(true) {
                            state.record(format!("start:{model}"));
                            let stream_state = state.clone();
                            let stream = futures_util::stream::unfold(0usize, move |i| {
                                let stream_state = stream_state.clone();
                                let model = model.clone();
                                async move {
                                    tokio::time::sleep(Duration::from_millis(200)).await;
                                    if i < 2 {
                                        Some((
                                            Ok::<Bytes, std::io::Error>(Bytes::from(
                                                "data: chunk\n\n",
                                            )),
                                            i + 1,
                                        ))
                                    } else {
                                        stream_state.record(format!("end:{model}"));
                                        None
                                    }
                                }
                            });
                            return Response::builder()
                                .header(header::CONTENT_TYPE, "text/event-stream")
                                .body(Body::from_stream(stream))
                                .unwrap();
                        }
                        let delay = body["delay_ms"].as_u64().unwrap_or(300);
                        stub_work(&state, &model, delay).await;
                        Json(json!({"id": "chatcmpl-stub", "model": model})).into_response()
                    },
                ),
            )
            .route(
                "/v1/embeddings",
                post(
                    |State(state): State<Arc<StubState>>, Json(body): Json<Value>| async move {
                        let model = body["model"].as_str().unwrap_or("?").to_string();
                        let delay = body["delay_ms"].as_u64().unwrap_or(300);
                        stub_work(&state, &format!("embed:{model}"), delay).await;
                        Json(json!({"data": []})).into_response()
                    },
                ),
            )
            .route(
                "/v1/audio/transcriptions",
                post(
                    |State(state): State<Arc<StubState>>, body: Bytes| async move {
                        let model = multipart_model(&body).unwrap_or_else(|| "?".into());
                        stub_work(&state, &format!("asr:{model}"), 50).await;
                        Json(json!({"text": "stub"})).into_response()
                    },
                ),
            )
            .route(
                "/v1/videos",
                post(
                    |State(state): State<Arc<StubState>>, Json(body): Json<Value>| async move {
                        let model = body["model"].as_str().unwrap_or("?").to_string();
                        let id = {
                            let mut seq = state.video_seq.lock().unwrap();
                            *seq += 1;
                            format!("vid_{seq}")
                        };
                        state.record(format!("start:video:{model}:{id}"));
                        Json(json!({"id": id, "status": "queued", "model": model})).into_response()
                    },
                ),
            )
            .route(
                "/v1/videos/{id}",
                get(
                    |State(state): State<Arc<StubState>>, Path(id): Path<String>| async move {
                        let status = state.poll_status.lock().unwrap().clone();
                        state.record(format!("poll:{id}:{status}"));
                        Json(json!({"id": id, "status": status})).into_response()
                    },
                ),
            )
            .route(
                "/v1/videos/{id}/content",
                get(
                    |State(state): State<Arc<StubState>>, Path(id): Path<String>| async move {
                        state.record(format!("content:{id}"));
                        "FAKEVIDEO".to_string()
                    },
                ),
            )
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), state)
    }

    fn stub_cfg(base: &str) -> ProxyConfig {
        ProxyConfig {
            default: Some(Upstream {
                name: None,
                base: base.to_string(),
            }),
            named: Vec::new(),
        }
    }

    fn guard_cfg(enabled: bool, wait_ms: u64, lease_ms: u64) -> GuardSettings {
        GuardSettings {
            enabled,
            wait_timeout: Duration::from_millis(wait_ms),
            video_lease: Duration::from_millis(lease_ms),
        }
    }

    fn json_headers() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        headers
    }

    async fn consume(resp: Response) -> (StatusCode, String) {
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    async fn chat_call(
        cfg: ProxyConfig,
        settings: GuardSettings,
        model: &str,
        delay_ms: u64,
    ) -> (StatusCode, String) {
        let body =
            Bytes::from(json!({"model": model, "delay_ms": delay_ms, "messages": []}).to_string());
        let resp = proxy_post_inner(
            &cfg,
            &settings,
            "chat/completions",
            None,
            json_headers(),
            body,
        )
        .await;
        consume(resp).await
    }

    async fn wait_event(state: &StubState, needle: &str) {
        for _ in 0..1000 {
            if state.events().iter().any(|e| e == needle) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!(
            "event {needle:?} never arrived; events: {:?}",
            state.events()
        );
    }

    #[tokio::test]
    async fn guard_different_model_queues_sequentially() {
        let (base, state) = spawn_stub().await;
        let cfg = stub_cfg(&base);
        let settings = guard_cfg(true, 10_000, 30_000);
        let a = tokio::spawn(chat_call(cfg.clone(), settings, "model-a", 600));
        wait_event(&state, "start:model-a").await;
        let b = tokio::spawn(chat_call(cfg.clone(), settings, "model-b", 50));
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            state.starts(),
            vec!["start:model-a"],
            "B must wait for A drain"
        );
        assert_eq!(a.await.unwrap().0, StatusCode::OK);
        assert_eq!(b.await.unwrap().0, StatusCode::OK);
        assert_eq!(
            state.starts(),
            vec!["start:model-a", "start:model-b"],
            "upstream order must be sequential A then B"
        );
        assert_eq!(state.max_active(), 1);
    }

    #[tokio::test]
    async fn guard_same_model_runs_in_parallel() {
        let (base, state) = spawn_stub().await;
        let cfg = stub_cfg(&base);
        let settings = guard_cfg(true, 10_000, 30_000);
        let a1 = tokio::spawn(chat_call(cfg.clone(), settings, "model-a", 500));
        let a2 = tokio::spawn(chat_call(cfg.clone(), settings, "model-a", 500));
        wait_event(&state, "start:model-a").await;
        for _ in 0..100 {
            if state.starts().len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            state.starts().len(),
            2,
            "both same-model requests in flight"
        );
        assert_eq!(state.max_active(), 2, "same-model overlap upstream");
        assert_eq!(a1.await.unwrap().0, StatusCode::OK);
        assert_eq!(a2.await.unwrap().0, StatusCode::OK);
    }

    #[tokio::test]
    async fn guard_off_allows_different_models_in_parallel() {
        let (base, state) = spawn_stub().await;
        let cfg = stub_cfg(&base);
        let settings = guard_cfg(false, 10_000, 30_000);
        let a = tokio::spawn(chat_call(cfg.clone(), settings, "model-a", 600));
        wait_event(&state, "start:model-a").await;
        let b = tokio::spawn(chat_call(cfg.clone(), settings, "model-b", 50));
        wait_event(&state, "start:model-b").await;
        assert_eq!(state.max_active(), 2);
        assert_eq!(a.await.unwrap().0, StatusCode::OK);
        assert_eq!(b.await.unwrap().0, StatusCode::OK);
    }

    #[tokio::test]
    async fn guard_fifo_batch_no_starvation() {
        let (base, state) = spawn_stub().await;
        let cfg = stub_cfg(&base);
        let settings = guard_cfg(true, 10_000, 30_000);
        let a = tokio::spawn(chat_call(cfg.clone(), settings, "model-a", 600));
        wait_event(&state, "start:model-a").await;
        let b = tokio::spawn(chat_call(cfg.clone(), settings, "model-b", 50));
        // Let B enqueue, then a later model-a must queue
        // behind B (strict FIFO), not jump in with active A.
        tokio::time::sleep(Duration::from_millis(150)).await;
        let a2 = tokio::spawn(chat_call(cfg.clone(), settings, "model-a", 50));
        assert_eq!(a.await.unwrap().0, StatusCode::OK);
        assert_eq!(b.await.unwrap().0, StatusCode::OK);
        assert_eq!(a2.await.unwrap().0, StatusCode::OK);
        assert_eq!(
            state.starts(),
            vec!["start:model-a", "start:model-b", "start:model-a"]
        );
    }

    #[tokio::test]
    async fn guard_wait_timeout_is_honest_503() {
        let (base, state) = spawn_stub().await;
        let cfg = stub_cfg(&base);
        let a = tokio::spawn(chat_call(
            cfg.clone(),
            guard_cfg(true, 10_000, 30_000),
            "model-a",
            800,
        ));
        wait_event(&state, "start:model-a").await;
        let (status, body) =
            chat_call(cfg.clone(), guard_cfg(true, 120, 30_000), "model-b", 50).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(body.contains("llm_proxy_model_guard_timeout"), "{body}");
        assert!(body.contains("model-b"), "{body}");
        assert_eq!(
            state.starts(),
            vec!["start:model-a"],
            "B never reached upstream"
        );
        assert_eq!(a.await.unwrap().0, StatusCode::OK);
    }

    #[tokio::test]
    async fn guard_streaming_chat_holds_until_stream_end() {
        let (base, state) = spawn_stub().await;
        let cfg = stub_cfg(&base);
        let settings = guard_cfg(true, 10_000, 30_000);
        let body =
            Bytes::from(json!({"model": "model-a", "stream": true, "messages": []}).to_string());
        let resp = proxy_post_inner(
            &cfg,
            &settings,
            "chat/completions",
            None,
            json_headers(),
            body,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        wait_event(&state, "start:model-a").await;
        let b = tokio::spawn(chat_call(cfg.clone(), settings, "model-b", 50));
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            state.starts(),
            vec!["start:model-a"],
            "B waits for stream end"
        );
        let (status, text) = consume(resp).await;
        assert_eq!(status, StatusCode::OK);
        assert!(text.contains("data: chunk"), "{text}");
        assert_eq!(b.await.unwrap().0, StatusCode::OK);
        assert_eq!(state.starts(), vec!["start:model-a", "start:model-b"]);
    }

    #[tokio::test]
    async fn guard_default_models_queue_across_modalities() {
        let (base, state) = spawn_stub().await;
        let cfg = stub_cfg(&base);
        let settings = guard_cfg(true, 10_000, 30_000);
        // chat "default" vs embeddings "default": different
        // physical models, must serialise.
        let a = tokio::spawn(chat_call(cfg.clone(), settings, "default", 600));
        wait_event(&state, "start:default").await;
        let embed_cfg = cfg.clone();
        let embed = tokio::spawn(async move {
            let body =
                Bytes::from(json!({"model": "default", "input": "x", "delay_ms": 50}).to_string());
            let resp = proxy_post_inner(
                &embed_cfg,
                &settings,
                "embeddings",
                None,
                json_headers(),
                body,
            )
            .await;
            consume(resp).await
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(state.starts(), vec!["start:default"]);
        assert_eq!(a.await.unwrap().0, StatusCode::OK);
        assert_eq!(embed.await.unwrap().0, StatusCode::OK);
        assert_eq!(state.starts(), vec!["start:default", "start:embed:default"]);
    }

    #[tokio::test]
    async fn guard_multipart_model_queues() {
        let (base, state) = spawn_stub().await;
        let cfg = stub_cfg(&base);
        let settings = guard_cfg(true, 10_000, 30_000);
        let a = tokio::spawn(chat_call(cfg.clone(), settings, "model-a", 600));
        wait_event(&state, "start:model-a").await;
        let asr_cfg = cfg.clone();
        let asr = tokio::spawn(async move {
            let mut headers = HeaderMap::new();
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("multipart/form-data; boundary=BOUNDARY"),
            );
            let body = Bytes::from(
                "--BOUNDARY\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nmodel-whisper\r\n--BOUNDARY\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\n\r\nRIFF\r\n--BOUNDARY--\r\n",
            );
            let resp = proxy_post_inner(
                &asr_cfg,
                &settings,
                "audio/transcriptions",
                None,
                headers,
                body,
            )
            .await;
            consume(resp).await
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(state.starts(), vec!["start:model-a"]);
        assert_eq!(a.await.unwrap().0, StatusCode::OK);
        assert_eq!(asr.await.unwrap().0, StatusCode::OK);
        assert_eq!(
            state.starts(),
            vec!["start:model-a", "start:asr:model-whisper"]
        );
    }

    async fn create_video(
        cfg: &ProxyConfig,
        settings: &GuardSettings,
        model: &str,
    ) -> (StatusCode, String) {
        let body = Bytes::from(json!({"model": model, "prompt": "b-roll"}).to_string());
        let resp = proxy_post_inner(cfg, settings, "videos", None, json_headers(), body).await;
        consume(resp).await
    }

    async fn video_id_call(
        cfg: &ProxyConfig,
        method: Method,
        path: &str,
        kind: IdKind,
    ) -> (StatusCode, String) {
        let resp = proxy_id_inner(cfg, method, path, None, None, HeaderMap::new(), kind).await;
        consume(resp).await
    }

    #[tokio::test]
    async fn guard_video_lease_released_by_terminal_poll() {
        let (base, state) = spawn_stub().await;
        let cfg = stub_cfg(&base);
        let settings = guard_cfg(true, 10_000, 30_000);
        let (status, body) = create_video(&cfg, &settings, "model-v").await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("vid_1"), "{body}");
        // Different model queues behind the async render
        // even though the create response already returned.
        let b = tokio::spawn(chat_call(cfg.clone(), settings, "model-b", 50));
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(state.starts(), vec!["start:video:model-v:vid_1"]);
        // Non-terminal poll keeps the lease.
        let (status, body) = video_id_call(
            &cfg,
            Method::GET,
            "videos/vid_1",
            IdKind::Poll("vid_1".into()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("in_progress"), "{body}");
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(state.starts(), vec!["start:video:model-v:vid_1"]);
        // Terminal poll releases; queued model proceeds.
        *state.poll_status.lock().unwrap() = "completed".to_string();
        let (status, _) = video_id_call(
            &cfg,
            Method::GET,
            "videos/vid_1",
            IdKind::Poll("vid_1".into()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(b.await.unwrap().0, StatusCode::OK);
        assert_eq!(
            state.starts(),
            vec!["start:video:model-v:vid_1", "start:model-b"]
        );
    }

    #[tokio::test]
    async fn guard_video_lease_released_by_content_download() {
        let (base, state) = spawn_stub().await;
        let cfg = stub_cfg(&base);
        let settings = guard_cfg(true, 10_000, 30_000);
        let (status, _) = create_video(&cfg, &settings, "model-v").await;
        assert_eq!(status, StatusCode::OK);
        let b = tokio::spawn(chat_call(cfg.clone(), settings, "model-b", 50));
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(state.starts(), vec!["start:video:model-v:vid_1"]);
        let (status, body) = video_id_call(
            &cfg,
            Method::GET,
            "videos/vid_1/content",
            IdKind::Content("vid_1".into()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "FAKEVIDEO");
        assert_eq!(b.await.unwrap().0, StatusCode::OK);
        assert_eq!(
            state.starts(),
            vec!["start:video:model-v:vid_1", "start:model-b"]
        );
    }

    #[tokio::test]
    async fn guard_video_lease_expires() {
        let (base, state) = spawn_stub().await;
        let cfg = stub_cfg(&base);
        let settings = guard_cfg(true, 10_000, 250);
        let (status, _) = create_video(&cfg, &settings, "model-v").await;
        assert_eq!(status, StatusCode::OK);
        let started = Instant::now();
        // No poll/content ever arrives: expiry alone must
        // free the queued model.
        let (status, _) = chat_call(cfg.clone(), settings, "model-b", 50).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            started.elapsed() >= Duration::from_millis(180),
            "B waited for lease expiry: {:?}",
            started.elapsed()
        );
        assert_eq!(
            state.starts(),
            vec!["start:video:model-v:vid_1", "start:model-b"]
        );
    }
}
