//! ACP proxy mode: expose RAXOR's ACP agents (Copilot, OpenCode,
//! fake, any registered stdio agent) to other apps over HTTP.
//!
//! OpenCode/Copilot only speak ACP over stdio; RAXOR already
//! spawns them and speaks ndJSON JSON-RPC (`AcpHandle`). This
//! module is a thin HTTP transport over that handle:
//!
//! - `POST /acp/v1/{agent_id}` — one JSON-RPC request.
//!   `initialize` spawns the agent and returns its result plus
//!   `result._meta.raxorProxySessionId`. Later requests carry
//!   that id in the `x-raxor-acp-session` header (or
//!   `params._meta.raxorProxySessionId`).
//! - `session/prompt` returns `text/event-stream`: every
//!   agent notification/request (`session/update`,
//!   `session/request_permission`, `fs/*`, `terminal/*`, …)
//!   as an SSE `data:` JSON-RPC message, then the final
//!   JSON-RPC response, then the stream closes.
//! - `POST /acp/v1/{agent_id}/respond` — answer an
//!   agent→client request seen on the stream:
//!   `{id, result}` or `{id, error}` with the session header.
//! - Notifications (no `id`, e.g. `session/cancel`) are
//!   forwarded and answered `202`.
//! - `DELETE /acp/v1/{agent_id}` with the session header
//!   drops the proxy session (agent process stdin closes).
//!
//! Auth is the normal RAXOR API-key middleware (Bearer key,
//! `run` scope). Proxy sessions are in-process only: they do
//! not survive a server restart and are not persisted as
//! conversations. That is deliberate for v1 — the proxied
//! app owns its session state, RAXOR owns process lifecycle,
//! auth, and transport.

use crate::bridge::{spawn_stdio, AcpHandle};
use crate::db::fetch_one;
use crate::AppState;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::stream;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex, OnceLock};

/// Preset ACP CLIs: (agent_id, command, args). RAXOR spawns
/// the ACP stdio process itself; the user only installs the
/// CLI and logs in once. claude/codex use the Zed ACP
/// adapters via npx.
pub const PRESETS: &[(&str, &str, &[&str])] = &[
    // Free-quota CLIs first: OpenCode free models, Copilot
    // Free, Kimi / Kilo / Cline free tiers (Qwen = BYOK/local),
    // Goose + Vibe via free provider tiers.
    ("opencode", "opencode", &["acp"]),
    ("copilot", "copilot", &["--acp", "--stdio"]),
    ("qwen", "qwen", &["--acp"]),
    ("kimi", "kimi", &["acp"]),
    ("kilo", "npx", &["-y", "@kilocode/cli", "acp"]),
    ("cline", "cline", &["--acp"]),
    ("goose", "goose", &["acp"]),
    ("vibe", "vibe-acp", &[]),
    // Famous free-quota CLIs: Antigravity (replaced Gemini
    // CLI free tier), Amp ($10/day free), Cursor (weekly).
    ("antigravity", "agy", &["acp"]),
    ("amp", "amp", &["acp"]),
    ("cursor", "cursor-agent", &["acp"]),
    ("claude", "npx", &["-y", "@zed-industries/claude-code-acp"]),
    ("codex", "npx", &["-y", "@zed-industries/codex-acp"]),
];

pub fn proxy_enabled() -> bool {
    matches!(
        std::env::var("RAXOR_ACP_PROXY").as_deref(),
        Ok("1") | Ok("true")
    )
}

/// Selected preset ids; empty env = all presets.
pub fn proxy_agents() -> Vec<String> {
    std::env::var("RAXOR_PROXY_AGENTS")
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn agent_allowed(agent_id: &str) -> bool {
    let selected = proxy_agents();
    selected.is_empty() || selected.iter().any(|a| a == agent_id)
}

fn sessions() -> &'static Mutex<HashMap<String, Arc<AcpHandle>>> {
    static SESSIONS: OnceLock<Mutex<HashMap<String, Arc<AcpHandle>>>> = OnceLock::new();
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn session_id_from(headers: &HeaderMap, params: &Value) -> Option<String> {
    headers
        .get("x-raxor-acp-session")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
        .or_else(|| {
            params["_meta"]["raxorProxySessionId"]
                .as_str()
                .map(|s| s.to_string())
        })
}

fn lookup(id: &str) -> Option<Arc<AcpHandle>> {
    sessions().lock().unwrap().get(id).cloned()
}

async fn spawn_for_agent(st: &AppState, agent_id: &str) -> anyhow::Result<Arc<AcpHandle>> {
    if !agent_allowed(agent_id) {
        anyhow::bail!(
            "agent {agent_id} not selected for proxy (RAXOR_PROXY_AGENTS / --{agent_id} flag)"
        );
    }
    // Preset CLI: spawn directly, no DB row needed.
    if let Some((_, command, args)) = PRESETS.iter().find(|(id, _, _)| *id == agent_id) {
        let cwd = crate::config::Config::absolutize(&st.cfg.lake_dir)
            .to_string_lossy()
            .to_string();
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        return spawn_stdio(command, &args, &cwd).await.map_err(|e| {
            anyhow::anyhow!("{e} — install the {agent_id} CLI and log in once; RAXOR starts its ACP automatically")
        });
    }
    let row = fetch_one(
        &st.pool,
        "SELECT command, args_json, enabled FROM agents WHERE id = ?",
        &[json!(agent_id)],
    )
    .await?
    .ok_or_else(|| anyhow::anyhow!("agent {agent_id} not found"))?;
    if row["enabled"].as_i64() == Some(0) {
        anyhow::bail!("agent {agent_id} is disabled");
    }
    let command = row["command"].as_str().unwrap_or_default().to_string();
    let args: Vec<String> = row["args_json"]
        .as_str()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();
    let cwd = crate::config::Config::absolutize(&st.cfg.lake_dir)
        .to_string_lossy()
        .to_string();
    spawn_stdio(&command, &args, &cwd).await
}

pub async fn acp_proxy(
    State(st): State<AppState>,
    Path(agent_id): Path<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    // Parse manually: curl -d defaults to form content-type;
    // don't reject JSON bodies over a missing header.
    let req: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    if !proxy_enabled() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "ACP proxy mode disabled; start raxor-server with --proxy (optionally --opencode/--copilot/--qwen/--kimi/--kilo/--cline/--goose/--vibe/--antigravity/--amp/--cursor/--claude/--codex)"})),
        )
            .into_response();
    }
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    let method = req["method"].as_str().unwrap_or_default().to_string();
    let mut params = req.get("params").cloned().unwrap_or_else(|| json!({}));
    if method.is_empty() {
        return Json(rpc_error(id, -32600, "missing method")).into_response();
    }

    // initialize: spawn a fresh agent process for this proxy session.
    if method == "initialize" {
        let handle = match spawn_for_agent(&st, &agent_id).await {
            Ok(h) => h,
            Err(e) => return Json(rpc_error(id, -32000, &e.to_string())).into_response(),
        };
        return match handle.request("initialize", params).await {
            Ok(mut result) => {
                let sid = raxor_core::new_id();
                sessions().lock().unwrap().insert(sid.clone(), handle);
                if let Some(obj) = result.as_object_mut() {
                    obj.insert("_meta".into(), json!({"raxorProxySessionId": sid}));
                }
                Json(json!({"jsonrpc": "2.0", "id": id, "result": result})).into_response()
            }
            Err(e) => Json(rpc_error(id, -32000, &e.to_string())).into_response(),
        };
    }

    let Some(sid) = session_id_from(&headers, &params) else {
        return Json(rpc_error(
            id,
            -32000,
            "missing x-raxor-acp-session header (from initialize result._meta.raxorProxySessionId)",
        ))
        .into_response();
    };
    let Some(handle) = lookup(&sid) else {
        return Json(rpc_error(
            id,
            -32000,
            "proxy session not found (server restart?)",
        ))
        .into_response();
    };
    if let Some(obj) = params.as_object_mut() {
        obj.remove("_meta");
    }

    // Notification (no id): forward, 202.
    if req.get("id").is_none() {
        handle.notify(&method, params).await;
        return StatusCode::ACCEPTED.into_response();
    }

    // session/prompt: stream agent messages as SSE until the
    // prompt response lands, then emit it and close.
    if method == "session/prompt" {
        let mut rx = handle.events.subscribe();
        let h = handle.clone();
        let prompt_id = id.clone();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<Value>();
        tokio::spawn(async move {
            let resp = match h.request("session/prompt", params).await {
                Ok(result) => json!({"jsonrpc": "2.0", "id": prompt_id, "result": result}),
                Err(e) => rpc_error(prompt_id, -32000, &e.to_string()),
            };
            let _ = done_tx.send(resp);
        });
        // Channel-backed stream: forwarder task owns rx/done.
        let (tx, rx_stream) = tokio::sync::mpsc::channel::<Result<Event, Infallible>>(64);
        tokio::spawn(async move {
            let mut done_rx = done_rx;
            loop {
                tokio::select! {
                    msg = rx.recv() => {
                        match msg {
                            Ok(v) => { if tx.send(Ok(Event::default().data(v.to_string()))).await.is_err() { break; } }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(_) => break,
                        }
                    }
                    resp = &mut done_rx => {
                        while let Ok(v) = rx.try_recv() {
                            let _ = tx.send(Ok(Event::default().data(v.to_string()))).await;
                        }
                        if let Ok(resp) = resp {
                            let _ = tx.send(Ok(Event::default().data(resp.to_string()))).await;
                        }
                        break;
                    }
                }
            }
        });
        let stream = stream::unfold(rx_stream, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        });
        return Sse::new(stream).into_response();
    }

    // Everything else (session/new, session/load, session/resume,
    // session/set_mode, session/set_config_option, authenticate, …)
    // is a plain request/response forward.
    match handle.request(&method, params).await {
        Ok(result) => Json(json!({"jsonrpc": "2.0", "id": id, "result": result})).into_response(),
        Err(e) => Json(rpc_error(id, -32000, &e.to_string())).into_response(),
    }
}

pub async fn acp_proxy_respond(
    Path(_agent_id): Path<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let req: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let Some(sid) = session_id_from(&headers, &req) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "missing x-raxor-acp-session header"})),
        )
            .into_response();
    };
    let Some(handle) = lookup(&sid) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "proxy session not found"})),
        )
            .into_response();
    };
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    if let Some(error) = req.get("error") {
        let _ = handle
            .writer
            .send(json!({"jsonrpc": "2.0", "id": id, "error": error}).to_string())
            .await;
    } else {
        handle
            .respond(&id, req.get("result").cloned().unwrap_or(Value::Null))
            .await;
    }
    StatusCode::ACCEPTED.into_response()
}

pub async fn acp_proxy_close(Path(_agent_id): Path<String>, headers: HeaderMap) -> Response {
    if let Some(sid) = headers
        .get("x-raxor-acp-session")
        .and_then(|v| v.to_str().ok())
    {
        sessions().lock().unwrap().remove(sid);
    }
    StatusCode::NO_CONTENT.into_response()
}
