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

pub fn agent_selected(agent_id: &str) -> bool {
    agent_allowed(agent_id)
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

fn is_executable(path: &std::path::Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|m| m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Is `command` resolvable on PATH as an executable (health
/// probe without spawning the agent; spawning is
/// initialize's job)?
pub fn command_on_path(command: &str) -> bool {
    if command.is_empty() {
        return false;
    }
    if command.contains('/') {
        return is_executable(std::path::Path::new(command));
    }
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|dir| is_executable(&dir.join(command))))
        .unwrap_or(false)
}

/// Package an `npx -y <package> …` preset would fetch. The
/// launcher (`npx`) being on PATH says nothing about the
/// package: kilo/claude/codex presets were shown assignable
/// on hosts with only opencode+copilot installed because
/// Node ships npx. Installed means the package itself is
/// present (npx cache or a global node_modules), or a direct
/// binary for the agent is on PATH.
pub fn npx_package(args: &[&str]) -> Option<String> {
    args.iter()
        .find(|a| !a.starts_with('-'))
        .map(|a| a.to_string())
}

fn package_in_node_modules(package: &str, node_modules: &std::path::Path) -> bool {
    node_modules.join(package).join("package.json").is_file()
}

/// Pure check over candidate roots (unit-testable): each root
/// is a directory that may contain `node_modules/<package>`
/// (global prefix / NODE_PATH entry) or, for the npx cache
/// root, `<hash>/node_modules/<package>` entries.
pub fn npx_package_installed_in(package: &str, roots: &[std::path::PathBuf]) -> bool {
    for root in roots {
        if package_in_node_modules(package, &root.join("node_modules"))
            || package_in_node_modules(package, root)
        {
            return true;
        }
        // npx cache: <root>/<hash>/node_modules/<package>
        if let Ok(entries) = std::fs::read_dir(root) {
            for entry in entries.flatten() {
                if package_in_node_modules(package, &entry.path().join("node_modules")) {
                    return true;
                }
            }
        }
    }
    false
}

pub fn npx_package_installed(package: &str) -> bool {
    let mut roots: Vec<std::path::PathBuf> = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        let home = std::path::PathBuf::from(home);
        roots.push(home.join(".npm").join("_npx"));
        roots.push(home.join(".npm-global").join("lib"));
        roots.push(home.join(".local").join("lib"));
    }
    if let Some(prefix) = std::env::var_os("npm_config_prefix") {
        roots.push(std::path::PathBuf::from(prefix).join("lib"));
    }
    if let Some(node_path) = std::env::var_os("NODE_PATH") {
        roots.extend(std::env::split_paths(&node_path));
    }
    for root in ["/usr/local/lib", "/opt/homebrew/lib", "/usr/lib"] {
        roots.push(std::path::PathBuf::from(root));
    }
    npx_package_installed_in(package, &roots)
}

/// Measured preset health: (installed, health, reason).
/// Catalog presence is not installation.
pub fn preset_health(id: &str, command: &str, args: &[&str]) -> (bool, &'static str, String) {
    if command == "npx" {
        let package = npx_package(args).unwrap_or_default();
        if command_on_path(id) {
            return (true, "cli_installed", format!("{id} binary on PATH"));
        }
        if npx_package_installed(&package) {
            return (
                true,
                "package_installed",
                format!("{package} present in npx cache / global node_modules"),
            );
        }
        return (
            false,
            "package_missing",
            format!(
                "npx launcher {} but {package} is not installed; catalog only, not assignable until installed",
                if command_on_path("npx") { "present" } else { "missing" }
            ),
        );
    }
    if command_on_path(command) {
        (
            true,
            "cli_installed",
            format!("{command} executable on PATH"),
        )
    } else {
        (
            false,
            "cli_missing",
            format!("{command} not on PATH; catalog only, not assignable until installed"),
        )
    }
}

/// Preset catalog with measured discovery state. Every preset
/// is listed (so the owner can see what could be installed),
/// but `assignable` is true only when installed + selected
/// (enabled) + healthy (not quota-cooled). Assignment UI and
/// routing must use assignable entries only.
pub fn preset_catalog() -> Vec<Value> {
    let cooled = crate::rsi::cooled_profiles();
    PRESETS
        .iter()
        .map(|(id, command, args)| {
            let (installed, health, reason) = preset_health(id, command, args);
            let selected = agent_allowed(id);
            let quota_cooled = cooled.iter().any(|c| c == id);
            let assignable = installed && selected && !quota_cooled;
            json!({
                "id": id,
                "kind": "preset",
                "transport": "acp",
                "command": command,
                "args": args,
                "package": if *command == "npx" { json!(npx_package(args)) } else { Value::Null },
                "installed": installed,
                "selected": selected,
                "enabled": selected,
                "health": if !selected { "not_selected" }
                          else if quota_cooled && installed { "quota_cooled" }
                          else { health },
                "health_reason": reason,
                "quota_cooled": quota_cooled,
                "assignable": assignable,
                "available_for_delegate": assignable,
            })
        })
        .collect()
}

/// ACP providers currently usable for delegation/assignment:
/// selected presets whose CLI/package is actually installed +
/// enabled registered agents whose command is installed,
/// minus quota-cooled ids. Measured availability, not config
/// intent — a catalog preset with no CLI installed (or only
/// the npx launcher present) is not available.
pub async fn available_acp_providers(st: &AppState) -> Vec<String> {
    let cooled = crate::rsi::cooled_profiles();
    let mut out: Vec<String> = Vec::new();
    for (id, command, args) in PRESETS {
        let (installed, _, _) = preset_health(id, command, args);
        if agent_allowed(id) && installed && !cooled.iter().any(|c| c == id) {
            out.push(id.to_string());
        }
    }
    if let Ok(rows) = crate::db::fetch_all(
        &st.pool,
        "SELECT id, command FROM agents WHERE enabled != 0",
        &[],
    )
    .await
    {
        for row in rows {
            if let (Some(id), Some(command)) = (row["id"].as_str(), row["command"].as_str()) {
                if !out.iter().any(|p| p == id)
                    && agent_allowed(id)
                    && command_on_path(command)
                    && !cooled.iter().any(|c| c == id)
                {
                    out.push(id.to_string());
                }
            }
        }
    }
    out
}

/// GET /acp/v1/agents — proxy discovery: presets + registered
/// agents with selection, CLI health, quota-cooldown state,
/// delegate capabilities, and measured Beta/UCB stats per
/// task_kind. Quota remaining/limit are provider-side and
/// unknown unless a leaf metric reported them (never invented).
pub async fn acp_discovery(State(st): State<AppState>) -> Response {
    if !proxy_enabled() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "ACP proxy mode disabled; start raxor-server with --proxy"})),
        )
            .into_response();
    }
    let cooled = crate::rsi::cooled_profiles();
    let stats = crate::telemetry::routing_stats(&st.pool).await;
    let stats_for = |provider: &str| -> Value {
        json!(stats
            .iter()
            .filter(|s| s.provider_id == provider)
            .collect::<Vec<_>>())
    };
    // Presets: full catalog, assignable only when measured
    // installed + selected + healthy (see preset_catalog).
    let catalog = preset_catalog();
    let mut agents: Vec<Value> = Vec::new();
    for mut entry in catalog.clone() {
        let id = entry["id"].as_str().unwrap_or_default().to_string();
        let cooled_flag = entry["quota_cooled"].clone();
        if let Some(obj) = entry.as_object_mut() {
            obj.insert("endpoint".into(), json!(format!("/acp/v1/{id}")));
            obj.insert(
                "quota".into(),
                json!({
                    "cooled": cooled_flag,
                    "remaining": Value::Null,
                    "limit": Value::Null,
                    "note": "provider-side; unknown until a task metric reports it",
                }),
            );
            obj.insert("capabilities".into(), json!({
                "acp": ["initialize", "session/new", "session/prompt",
                        "session/cancel", "session/load", "session/resume"],
                "delegate_task_kinds": raxor_workflow::rsi::ACP_BOTTLENECK_KINDS,
                "preferred_delegate": raxor_workflow::rsi::ACP_DELEGATE_PREFERENCE.contains(&id.as_str()),
            }));
            obj.insert("provider_stats".into(), stats_for(&id));
        }
        agents.push(entry);
    }
    if let Ok(rows) = crate::db::fetch_all(
        &st.pool,
        "SELECT id, name, transport, command, enabled, endpoint_ref FROM agents ORDER BY id",
        &[],
    )
    .await
    {
        for row in rows {
            let id = row["id"].as_str().unwrap_or_default().to_string();
            if PRESETS.iter().any(|(p, _, _)| *p == id) {
                continue;
            }
            let enabled = row["enabled"].as_i64() != Some(0);
            let command = row["command"].as_str().unwrap_or_default();
            let installed = !command.is_empty() && command_on_path(command);
            let remote = row["endpoint_ref"].as_str().filter(|s| !s.is_empty());
            let selected = agent_allowed(&id);
            let quota_cooled = cooled.iter().any(|c| c == &id);
            // Assignable only on measured health: an enabled
            // stdio agent whose command is installed. A remote
            // endpoint alone is configured, not health-probed,
            // so it stays catalog/configured, not assignable
            // for delegate/assignment routing.
            let assignable = selected && enabled && installed && !quota_cooled;
            agents.push(json!({
                "id": id,
                "name": row["name"],
                "kind": "registered",
                "transport": row["transport"],
                "command": row["command"],
                "endpoint": format!("/acp/v1/{id}"),
                "remote_endpoint": remote,
                "installed": installed,
                "selected": selected,
                "enabled": enabled,
                "health": if !enabled { "disabled" }
                          else if quota_cooled && installed { "quota_cooled" }
                          else if installed { "cli_installed" }
                          else if remote.is_some() { "remote_configured_unprobed" }
                          else { "cli_missing" },
                "health_reason": if assignable { "command executable on PATH" }
                    else if !enabled { "agent disabled" }
                    else if remote.is_some() && !installed { "remote endpoint configured but not health-probed; not assignable" }
                    else { "command not installed; not assignable" },
                "quota_cooled": quota_cooled,
                "assignable": assignable,
                "available_for_delegate": assignable,
                "quota": {
                    "cooled": quota_cooled,
                    "remaining": Value::Null,
                    "limit": Value::Null,
                    "note": "provider-side; unknown until a task metric reports it",
                },
                "capabilities": {
                    "acp": ["initialize", "session/new", "session/prompt", "session/cancel"],
                    "delegate_task_kinds": raxor_workflow::rsi::ACP_BOTTLENECK_KINDS,
                    "preferred_delegate": false,
                },
                "provider_stats": stats_for(&id),
            }));
        }
    }
    let assignable_ids: Vec<Value> = agents
        .iter()
        .filter(|a| a["assignable"] == json!(true))
        .map(|a| a["id"].clone())
        .collect();
    Json(json!({
        "schema": "raxor.acp-discovery.v1",
        "proxy_enabled": true,
        // Full catalog (presets + registered) with measured
        // installed/enabled/health; only `assignable` entries
        // may be assigned/routed to.
        "agents": agents,
        "preset_catalog": catalog,
        "assignable_ids": assignable_ids,
    }))
    .into_response()
}

/// Run one bounded delegate prompt on an ACP provider (preset or
/// registered stdio agent): initialize -> session/new ->
/// session/prompt, collecting agent text. Permission requests
/// are denied (delegate is read/analysis by policy; mutating
/// work goes through the normal approval-gated tools), so an
/// ACP delegate can never silently write.
pub async fn run_acp_delegate(
    st: &AppState,
    provider_id: &str,
    task: &str,
    cwd: &str,
) -> anyhow::Result<String> {
    let handle = spawn_for_agent(st, provider_id).await?;
    handle
        .request(
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": {},
                "clientInfo": {"name": "raxor-delegate", "version": "1"},
            }),
        )
        .await?;
    let session = handle
        .request("session/new", json!({"cwd": cwd, "mcpServers": []}))
        .await?;
    let session_id = session["sessionId"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("ACP {provider_id} session/new returned no sessionId"))?
        .to_string();
    let mut rx = handle.events.subscribe();
    let h = handle.clone();
    let prompt = format!(
        "You are a bounded RAXOR delegate. Complete only this task and \
         return a compact summary with concrete findings. Do not modify \
         files.\n\n{task}"
    );
    let prompt_fut = tokio::spawn(async move {
        h.request(
            "session/prompt",
            json!({
                "sessionId": session_id,
                "prompt": [{"type": "text", "text": prompt}],
            }),
        )
        .await
    });
    let mut text = String::new();
    let mut prompt_fut = prompt_fut;
    loop {
        tokio::select! {
            msg = rx.recv() => {
                match msg {
                    Ok(v) => {
                        if v["method"] == "session/request_permission" {
                            if let Some(id) = v.get("id") {
                                handle.respond(id, json!({
                                    "outcome": {"outcome": "cancelled"}
                                })).await;
                            }
                        } else if v["method"] == "session/update" {
                            let update = &v["params"]["update"];
                            if update["sessionUpdate"] == "agent_message_chunk" {
                                if let Some(chunk) = update["content"]["text"].as_str() {
                                    text.push_str(chunk);
                                }
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
            result = &mut prompt_fut => {
                // Drain trailing updates briefly.
                while let Ok(v) = rx.try_recv() {
                    let update = &v["params"]["update"];
                    if update["sessionUpdate"] == "agent_message_chunk" {
                        if let Some(chunk) = update["content"]["text"].as_str() {
                            text.push_str(chunk);
                        }
                    }
                }
                result??;
                break;
            }
        }
    }
    if text.trim().is_empty() {
        anyhow::bail!("ACP {provider_id} delegate returned no text");
    }
    Ok(text)
}

#[cfg(test)]
mod discovery_tests {
    use super::*;

    #[test]
    fn command_on_path_checks() {
        assert!(command_on_path("sh"));
        assert!(!command_on_path("raxor-definitely-not-a-cli-xyz"));
        assert!(command_on_path("/bin/sh") || command_on_path("/usr/bin/sh"));
    }

    #[test]
    fn npx_launcher_alone_is_not_installed() {
        // Regression: kilo shown assignable on a host with only
        // opencode+copilot installed, because npx ships with
        // Node. Package presence is the installed signal.
        assert_eq!(
            npx_package(&["-y", "@kilocode/cli", "acp"]).as_deref(),
            Some("@kilocode/cli")
        );
        let dir = std::env::temp_dir().join(format!("raxor-npx-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!npx_package_installed_in(
            "@kilocode/cli",
            std::slice::from_ref(&dir)
        ));
        // npx cache layout: <root>/<hash>/node_modules/<pkg>
        let pkg = dir
            .join("abc123")
            .join("node_modules")
            .join("@kilocode")
            .join("cli");
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(pkg.join("package.json"), "{}").unwrap();
        assert!(npx_package_installed_in(
            "@kilocode/cli",
            std::slice::from_ref(&dir)
        ));
        assert!(!npx_package_installed_in(
            "@zed-industries/codex-acp",
            std::slice::from_ref(&dir)
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
