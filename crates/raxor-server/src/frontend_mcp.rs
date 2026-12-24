//! C2 frontend tools as a real MCP server (LI 2026-12-25).
//!
//! Real ACP agents (Copilot) rightly refuse the old
//! `[raxor frontend tools]` prompt text block: it is not a callable
//! tool registration. Instead the bridge passes an MCP server in
//! ACP `session/new|load|resume` `mcpServers`: this same binary
//! re-invoked as `raxor-server frontend-mcp` (stdio NDJSON MCP).
//! The agent spawns it; it proxies `tools/list` / `tools/call`
//! back to raxor-server over loopback HTTP, authenticated by a
//! per-session token handed over in the MCP server env (never in
//! the prompt, never to the browser). raxor-server queues the call
//! for the conversation; the browser host polls, executes the
//! registered handler (mutating tools only after the confirm card),
//! and posts the result, which unblocks the agent's `tools/call`
//! mid-prompt — no turn-boundary follow-up run.
//!
//! Tool declarations arrive per run (AG-UI `tools`) and are
//! registered against the ACP session record before the prompt;
//! the MCP subprocess polls the registry version and emits
//! `notifications/tools/list_changed` when the host tool set
//! changes, so a session seeded before tools were known still
//! learns them (agents that ignore list_changed see the tools
//! from the next session).

use crate::routes::{bad, err, not_found, ApiResult};
use crate::AppState;
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    Json,
};
use raxor_core::{constant_time_eq, new_id};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{oneshot, Mutex};

pub const MCP_SERVER_NAME: &str = "raxor-frontend";
const CALL_TIMEOUT_SECS: u64 = 180;

#[derive(Clone)]
struct SessionEntry {
    conversation_id: Option<String>,
    token: String,
    tools: Vec<Value>,
    version: u64,
}

struct CallEntry {
    id: String,
    session_record_id: String,
    conversation_id: String,
    name: String,
    args: Value,
    tx: Option<oneshot::Sender<Value>>,
}

#[derive(Default)]
struct Inner {
    sessions: HashMap<String, SessionEntry>,
    calls: HashMap<String, CallEntry>,
}

#[derive(Clone, Default)]
pub struct FrontendMcpState {
    inner: Arc<Mutex<Inner>>,
}

impl FrontendMcpState {
    /// Per-session token for the MCP subprocess env. Stable for the
    /// life of the server process so a respawned agent session gets
    /// the same credential its predecessor's subprocess used.
    pub async fn token_for(&self, session_record_id: &str) -> String {
        let mut inner = self.inner.lock().await;
        let entry = inner
            .sessions
            .entry(session_record_id.to_string())
            .or_insert_with(|| SessionEntry {
                conversation_id: None,
                token: new_id(),
                tools: Vec::new(),
                version: 0,
            });
        entry.token.clone()
    }

    /// Register the host tools declared for this run against the
    /// ACP session. Version bumps only on change, which is what
    /// the MCP subprocess turns into `tools/list_changed`.
    pub async fn register_tools(
        &self,
        session_record_id: &str,
        conversation_id: &str,
        tools: Vec<Value>,
    ) {
        let mut inner = self.inner.lock().await;
        let entry = inner
            .sessions
            .entry(session_record_id.to_string())
            .or_insert_with(|| SessionEntry {
                conversation_id: None,
                token: new_id(),
                tools: Vec::new(),
                version: 0,
            });
        entry.conversation_id = Some(conversation_id.to_string());
        if entry.tools != tools {
            entry.tools = tools;
            entry.version += 1;
        }
    }

    async fn session_for_token(&self, token: &str) -> Option<(String, SessionEntry)> {
        let inner = self.inner.lock().await;
        inner
            .sessions
            .iter()
            .find(|(_, e)| constant_time_eq(&e.token, token))
            .map(|(id, e)| (id.clone(), e.clone()))
    }

    /// Queue a call from the MCP subprocess and wait for the
    /// browser host to execute it. Returns the MCP tool result.
    async fn call(
        &self,
        session_record_id: &str,
        conversation_id: &str,
        name: &str,
        args: Value,
    ) -> Value {
        let (tx, rx) = oneshot::channel::<Value>();
        let id = new_id();
        {
            let mut inner = self.inner.lock().await;
            inner.calls.insert(
                id.clone(),
                CallEntry {
                    id: id.clone(),
                    session_record_id: session_record_id.to_string(),
                    conversation_id: conversation_id.to_string(),
                    name: name.to_string(),
                    args,
                    tx: Some(tx),
                },
            );
        }
        let waited =
            tokio::time::timeout(std::time::Duration::from_secs(CALL_TIMEOUT_SECS), rx).await;
        // Clean up either way; a late browser result then 404s.
        self.inner.lock().await.calls.remove(&id);
        match waited {
            Ok(Ok(result)) => result,
            _ => mcp_tool_result(
                &json!({"error": format!(
                    "frontend tool {name} timed out waiting for the host page")}),
                true,
            ),
        }
    }

    async fn pending_for_conversation(&self, conversation_id: &str) -> Vec<Value> {
        let inner = self.inner.lock().await;
        let mut calls: Vec<&CallEntry> = inner
            .calls
            .values()
            .filter(|c| c.conversation_id == conversation_id && c.tx.is_some())
            .collect();
        calls.sort_by(|a, b| a.id.cmp(&b.id));
        calls
            .iter()
            .map(|c| {
                json!({"id": c.id, "name": c.name, "args": c.args,
                            "sessionRecordId": c.session_record_id})
            })
            .collect()
    }

    async fn resolve(&self, call_id: &str, result: Value) -> bool {
        let mut inner = self.inner.lock().await;
        match inner.calls.get_mut(call_id) {
            Some(call) => match call.tx.take() {
                Some(tx) => tx.send(result).is_ok(),
                None => false,
            },
            None => false,
        }
    }
}

/// MCP `tools/list` entry shape from a validated AG-UI declaration.
pub fn mcp_tool_entry(tool: &Value) -> Value {
    json!({
        "name": tool["name"],
        "description": tool["description"],
        "inputSchema": if tool["parameters"].is_object() {
            tool["parameters"].clone()
        } else {
            json!({"type": "object", "properties": {}})
        },
    })
}

/// MCP tool result: text content always (every client renders it),
/// structuredContent when the host returned an object.
pub fn mcp_tool_result(value: &Value, is_error: bool) -> Value {
    let text = match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let mut result = json!({
        "content": [{"type": "text", "text": text}],
        "isError": is_error,
    });
    if value.is_object() {
        result["structuredContent"] = value.clone();
    }
    result
}

/// ACP `mcpServers` entry for session setup (stdio transport).
/// `command` is this server binary; the agent spawns it with the
/// env below. Loopback URL derived from the bind address.
pub fn mcp_servers_json(bind: &str, session_record_id: &str, token: &str) -> Value {
    let host_port = bind
        .strip_prefix("0.0.0.0:")
        .map(|p| format!("127.0.0.1:{p}"))
        .or_else(|| bind.strip_prefix("[::]:").map(|p| format!("127.0.0.1:{p}")))
        .unwrap_or_else(|| bind.to_string());
    let command = server_command();
    json!([{
        "name": MCP_SERVER_NAME,
        "command": command,
        "args": ["frontend-mcp"],
        "env": [
            {"name": "RAXOR_FRONTEND_MCP_URL",
             "value": format!("http://{host_port}")},
            {"name": "RAXOR_FRONTEND_MCP_TOKEN", "value": token},
            {"name": "RAXOR_FRONTEND_MCP_SESSION",
             "value": session_record_id},
        ],
    }])
}

/// The MCP subprocess is this server binary re-invoked. Under
/// `cargo test` current_exe is the test harness, so resolve the
/// sibling `raxor-server` binary (target/debug/raxor-server next
/// to deps/) when current_exe is not it.
pub fn server_command() -> String {
    if let Ok(p) = std::env::var("RAXOR_SERVER_BIN") {
        if !p.is_empty() {
            return p;
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        let stem = exe
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        if stem == "raxor-server" {
            return exe.display().to_string();
        }
        // Walk ancestors: cargo test binaries live under
        // target/debug/build/<pkg>/<hash>/out/, the server binary
        // at target/debug/raxor-server.
        let mut dir = exe.parent();
        while let Some(d) = dir {
            let cand = d.join("raxor-server");
            if cand.is_file() {
                return cand.display().to_string();
            }
            dir = d.parent();
        }
        return exe.display().to_string();
    }
    "raxor-server".to_string()
}

fn token_from(headers: &HeaderMap) -> Option<String> {
    headers
        .get("x-raxor-frontend-mcp-token")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
}

/// POST /api/v1/frontend-mcp/tools — MCP subprocess only (token
/// auth in handler; normal API auth does not apply to this path).
pub async fn mcp_tools(State(st): State<AppState>, headers: HeaderMap) -> ApiResult {
    let token = token_from(&headers).ok_or_else(|| bad("missing frontend-mcp token"))?;
    let (_, entry) = st
        .frontend_mcp
        .session_for_token(&token)
        .await
        .ok_or_else(|| err(StatusCode::UNAUTHORIZED, "invalid frontend-mcp token"))?;
    Ok(Json(json!({
        "tools": entry.tools.iter().map(mcp_tool_entry).collect::<Vec<_>>(),
        "version": entry.version,
    }))
    .into_response())
}

/// POST /api/v1/frontend-mcp/call {name, arguments} — blocks until
/// the browser host executes the tool (or timeout).
pub async fn mcp_call(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult {
    let token = token_from(&headers).ok_or_else(|| bad("missing frontend-mcp token"))?;
    let (session_record_id, entry) = st
        .frontend_mcp
        .session_for_token(&token)
        .await
        .ok_or_else(|| err(StatusCode::UNAUTHORIZED, "invalid frontend-mcp token"))?;
    let name = body["name"].as_str().unwrap_or("");
    if !entry.tools.iter().any(|t| t["name"] == name) {
        return Ok(Json(mcp_tool_result(
            &json!({"error": format!("frontend tool {name} is not registered by the host page")}),
            true,
        ))
        .into_response());
    }
    let conversation_id = entry.conversation_id.clone().unwrap_or_default();
    let args = if body["arguments"].is_object() {
        body["arguments"].clone()
    } else {
        json!({})
    };
    let result = st
        .frontend_mcp
        .call(&session_record_id, &conversation_id, name, args)
        .await;
    Ok(Json(result).into_response())
}

/// GET /api/v1/conversations/{id}/frontend-tool-calls — browser
/// host polling for calls the agent made through MCP.
pub async fn list_pending_calls(
    State(st): State<AppState>,
    Path(conversation_id): Path<String>,
) -> ApiResult {
    Ok(Json(json!({
        "items": st.frontend_mcp.pending_for_conversation(&conversation_id).await,
    }))
    .into_response())
}

/// POST /api/v1/frontend-tool-calls/{id}/result {result} | {error}
pub async fn post_call_result(
    State(st): State<AppState>,
    Path(call_id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    let (value, is_error) = if let Some(error) = body.get("error") {
        (json!({"error": error}), true)
    } else {
        (body.get("result").cloned().unwrap_or(Value::Null), false)
    };
    if st
        .frontend_mcp
        .resolve(&call_id, mcp_tool_result(&value, is_error))
        .await
    {
        Ok(Json(json!({"ok": true})).into_response())
    } else {
        Err(not_found("frontend tool call"))
    }
}

/// Pure MCP request handling for the non-call methods (unit
/// tested); `tools/call` is proxied over HTTP by the subprocess.
pub fn mcp_handle_local(msg: &Value, tools: &[Value]) -> Option<Value> {
    let id = msg.get("id").cloned()?;
    let method = msg["method"].as_str().unwrap_or("");
    let result = match method {
        "initialize" => json!({
            "protocolVersion": msg["params"]["protocolVersion"]
                .as_str().unwrap_or("2025-03-26"),
            "capabilities": {"tools": {"listChanged": true}},
            "serverInfo": {"name": MCP_SERVER_NAME,
                           "version": env!("CARGO_PKG_VERSION")},
        }),
        "ping" => json!({}),
        "tools/list" => json!({
            "tools": tools.iter().map(mcp_tool_entry).collect::<Vec<_>>(),
        }),
        _ => {
            return Some(json!({"jsonrpc": "2.0", "id": id,
                "error": {"code": -32601,
                          "message": format!("method not found: {method}")}}));
        }
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

struct McpClient {
    base: String,
    token: String,
    http: reqwest::Client,
}

impl McpClient {
    fn from_env() -> Self {
        Self {
            base: std::env::var("RAXOR_FRONTEND_MCP_URL")
                .unwrap_or_else(|_| "http://127.0.0.1:8787".into()),
            token: std::env::var("RAXOR_FRONTEND_MCP_TOKEN").unwrap_or_default(),
            http: reqwest::Client::new(),
        }
    }
    async fn fetch_tools(&self) -> (Vec<Value>, u64) {
        let resp = self
            .http
            .post(format!("{}/api/v1/frontend-mcp/tools", self.base))
            .header("x-raxor-frontend-mcp-token", &self.token)
            .header("content-type", "application/json")
            .body("{}")
            .send()
            .await;
        match resp {
            Ok(r) if r.status().is_success() => {
                let body: Value = r
                    .text()
                    .await
                    .ok()
                    .and_then(|t| serde_json::from_str(&t).ok())
                    .unwrap_or_else(|| json!({}));
                // Server returns MCP-shaped entries already; keep
                // them verbatim for tools/list.
                let tools = body["tools"].as_array().cloned().unwrap_or_default();
                (tools, body["version"].as_u64().unwrap_or(0))
            }
            _ => (Vec::new(), 0),
        }
    }
    async fn call_tool(&self, name: &str, args: &Value) -> Value {
        let resp = self
            .http
            .post(format!("{}/api/v1/frontend-mcp/call", self.base))
            .header("x-raxor-frontend-mcp-token", &self.token)
            .header("content-type", "application/json")
            .body(json!({"name": name, "arguments": args}).to_string())
            .timeout(std::time::Duration::from_secs(CALL_TIMEOUT_SECS + 30))
            .send()
            .await;
        match resp {
            Ok(r) if r.status().is_success() => r
                .text()
                .await
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or_else(|| mcp_tool_result(&json!({"error": "bad bridge response"}), true)),
            Ok(r) => mcp_tool_result(
                &json!({"error": format!("frontend tool bridge HTTP {}", r.status())}),
                true,
            ),
            Err(e) => mcp_tool_result(
                &json!({"error": format!("frontend tool bridge unreachable: {e}")}),
                true,
            ),
        }
    }
}

/// `raxor-server frontend-mcp`: stdio MCP server the ACP agent
/// spawns. NDJSON JSON-RPC on stdin/stdout; logs to stderr only.
pub async fn run_stdio() -> anyhow::Result<()> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let client = Arc::new(McpClient::from_env());
    let stdout = Arc::new(Mutex::new(tokio::io::stdout()));
    let send = {
        let stdout = stdout.clone();
        move |v: Value| {
            let stdout = stdout.clone();
            async move {
                let mut out = stdout.lock().await;
                let _ = out.write_all(format!("{v}\n").as_bytes()).await;
                let _ = out.flush().await;
            }
        }
    };
    // tools/list_changed poller: host tools are declared per run,
    // after session setup may already have listed an empty set.
    {
        let client = client.clone();
        let send = send.clone();
        tokio::spawn(async move {
            let mut seen: Option<u64> = None;
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                let (_, version) = client.fetch_tools().await;
                match seen {
                    None => seen = Some(version),
                    Some(prev) if prev != version => {
                        seen = Some(version);
                        send(json!({"jsonrpc": "2.0",
                            "method": "notifications/tools/list_changed"}))
                        .await;
                    }
                    _ => {}
                }
            }
        });
    }
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let method = msg["method"].as_str().unwrap_or("").to_string();
        if msg.get("id").is_none() {
            continue; // notification (initialized, cancelled, …)
        }
        let id = msg["id"].clone();
        match method.as_str() {
            "tools/list" => {
                let (tools, _) = client.fetch_tools().await;
                send(json!({"jsonrpc": "2.0", "id": id,
                            "result": {"tools": tools}}))
                .await;
            }
            "tools/call" => {
                // Spawned: a call blocks on the browser host (and
                // possibly a user confirm) while other requests
                // (ping, list) must still be answered.
                let client = client.clone();
                let send = send.clone();
                let name = msg["params"]["name"].as_str().unwrap_or("").to_string();
                let args = msg["params"]["arguments"].clone();
                tokio::spawn(async move {
                    let result = client.call_tool(&name, &args).await;
                    send(json!({"jsonrpc": "2.0", "id": id, "result": result})).await;
                });
            }
            _ => {
                if let Some(resp) = mcp_handle_local(&msg, &[]) {
                    send(resp).await;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_initialize_list_ping_unknown() {
        let tools = vec![json!({"name": "get_host_value",
            "description": "read", "parameters": {"type": "object"}})];
        let init = mcp_handle_local(
            &json!({"jsonrpc":"2.0","id":1,"method":"initialize",
                    "params":{"protocolVersion":"2025-03-26"}}),
            &tools,
        )
        .unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(init["result"]["capabilities"]["tools"]["listChanged"], true);
        let list = mcp_handle_local(
            &json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
            &tools,
        )
        .unwrap();
        assert_eq!(list["result"]["tools"][0]["name"], "get_host_value");
        assert_eq!(list["result"]["tools"][0]["inputSchema"]["type"], "object");
        let unknown = mcp_handle_local(
            &json!({"jsonrpc":"2.0","id":3,"method":"resources/list"}),
            &tools,
        )
        .unwrap();
        assert_eq!(unknown["error"]["code"], -32601);
        // Notification: no response.
        assert!(mcp_handle_local(
            &json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            &tools,
        )
        .is_none());
    }

    #[test]
    fn mcp_result_shape() {
        let ok = mcp_tool_result(&json!({"value": "host-value-42"}), false);
        assert_eq!(ok["isError"], false);
        assert!(ok["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("host-value-42"));
        assert_eq!(ok["structuredContent"]["value"], "host-value-42");
        let err = mcp_tool_result(&json!({"error": "declined"}), true);
        assert_eq!(err["isError"], true);
    }

    #[tokio::test]
    async fn registry_call_resolve_roundtrip() {
        let state = FrontendMcpState::default();
        let token = state.token_for("sess-1").await;
        assert_eq!(token, state.token_for("sess-1").await);
        state
            .register_tools(
                "sess-1",
                "conv-1",
                vec![json!({"name": "get_host_value", "description": "read",
                            "parameters": {"type": "object"}})],
            )
            .await;
        let (sid, entry) = state.session_for_token(&token).await.unwrap();
        assert_eq!(sid, "sess-1");
        assert_eq!(entry.version, 1);
        assert!(state.session_for_token("wrong").await.is_none());
        // Call blocks until the browser resolves it.
        let call_state = state.clone();
        let call = tokio::spawn(async move {
            call_state
                .call("sess-1", "conv-1", "get_host_value", json!({}))
                .await
        });
        let mut pending = Vec::new();
        for _ in 0..50 {
            pending = state.pending_for_conversation("conv-1").await;
            if !pending.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0]["name"], "get_host_value");
        let call_id = pending[0]["id"].as_str().unwrap().to_string();
        assert!(
            state
                .resolve(
                    &call_id,
                    mcp_tool_result(&json!({"value": "host-value-42"}), false),
                )
                .await
        );
        // Second resolve: already settled.
        assert!(
            !state
                .resolve(&call_id, mcp_tool_result(&json!({}), false))
                .await
        );
        let result = call.await.unwrap();
        assert!(result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("host-value-42"));
        assert!(state.pending_for_conversation("conv-1").await.is_empty());
    }

    #[test]
    fn mcp_servers_entry_shape() {
        let v = mcp_servers_json("0.0.0.0:8787", "sess-1", "tok");
        assert_eq!(v[0]["name"], "raxor-frontend");
        assert_eq!(v[0]["args"][0], "frontend-mcp");
        let env = v[0]["env"].as_array().unwrap();
        assert!(env.iter().any(
            |e| e["name"] == "RAXOR_FRONTEND_MCP_URL" && e["value"] == "http://127.0.0.1:8787"
        ));
        assert!(env
            .iter()
            .any(|e| e["name"] == "RAXOR_FRONTEND_MCP_TOKEN" && e["value"] == "tok"));
    }
}
