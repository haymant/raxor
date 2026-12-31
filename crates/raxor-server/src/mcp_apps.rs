//! Thin generic MCP Apps host (docs/MCP-APPS-HOST.md).
//! No app-specific code: operator configures stdio MCP servers in
//! RAXOR_MCP_APPS_JSON; we spawn per call, speak JSON-RPC, serve the
//! ui:// HTML resource and route tools/call with an approval gate
//! for mutating tools.
use axum::{extract::Path, http::StatusCode, Json};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct McpAppConfig {
    pub id: String,
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

pub fn parse_apps(raw: Option<&str>) -> Vec<McpAppConfig> {
    let Some(raw) = raw.filter(|s| !s.trim().is_empty()) else {
        return vec![];
    };
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(raw) else {
        tracing::warn!("RAXOR_MCP_APPS_JSON is not a JSON array; ignoring");
        return vec![];
    };
    items
        .iter()
        .filter_map(|it| {
            let id = it["id"].as_str()?.to_string();
            if id.is_empty()
                || !id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
            {
                return None;
            }
            Some(McpAppConfig {
                name: it["name"].as_str().unwrap_or(&id).to_string(),
                command: it["command"].as_str()?.to_string(),
                args: it["args"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default(),
                env: it["env"]
                    .as_object()
                    .map(|o| {
                        o.iter()
                            .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                            .collect()
                    })
                    .unwrap_or_default(),
                id,
            })
        })
        .collect()
}

fn configured() -> Vec<McpAppConfig> {
    parse_apps(std::env::var("RAXOR_MCP_APPS_JSON").ok().as_deref())
}

pub fn is_mutating(tool: &Value) -> bool {
    if let Some(ro) = tool["annotations"]["readOnlyHint"].as_bool() {
        return !ro;
    }
    let name = tool["name"].as_str().unwrap_or("");
    const READ: [&str; 5] = ["list_", "get_", "status", "search_", "read_"];
    if READ.iter().any(|p| name.starts_with(p)) {
        return false;
    }
    const WRITE: [&str; 9] = [
        "review_", "resolve_", "write_", "create_", "update_", "delete_", "set_", "publish_",
        "edit_",
    ];
    // Unknown verbs fail closed as mutating.
    WRITE.iter().any(|p| name.starts_with(p)) || !name.is_empty()
}

struct Session {
    child: Child,
    stdin: std::process::ChildStdin,
    stdout: BufReader<std::process::ChildStdout>,
    next_id: u64,
}
impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Session {
    fn spawn(app: &McpAppConfig) -> Result<Self, String> {
        let mut cmd = Command::new(&app.command);
        cmd.args(&app.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (k, v) in &app.env {
            cmd.env(k, v);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("cannot start MCP app '{}': {e}", app.id))?;
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let mut s = Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        };
        s.call(
            "initialize",
            json!({"protocolVersion": "2025-06-18", "capabilities": {},
                   "clientInfo": {"name": "raxor", "version": "0.1.0"}}),
        )?;
        Ok(s)
    }
    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let req = json!({"jsonrpc": "2.0", "id": id, "method": method,
                         "params": params});
        writeln!(self.stdin, "{req}").map_err(|e| format!("mcp write: {e}"))?;
        self.stdin.flush().map_err(|e| format!("mcp flush: {e}"))?;
        // Bounded read: poll lines with a deadline via a thread-free
        // approach is not portable; apps are local and line-based,
        // so rely on overall request timeout at the HTTP layer and
        // cap lines read.
        for _ in 0..1000 {
            let mut line = String::new();
            let n = self
                .stdout
                .read_line(&mut line)
                .map_err(|e| format!("mcp read: {e}"))?;
            if n == 0 {
                return Err("MCP app exited without responding".into());
            }
            let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            if v["id"].as_u64() != Some(id) {
                continue; // notification / other
            }
            if let Some(err) = v.get("error") {
                return Err(format!(
                    "MCP error: {}",
                    err["message"].as_str().unwrap_or(&err.to_string())
                ));
            }
            return Ok(v["result"].clone());
        }
        Err("MCP app sent too many non-response lines".into())
    }
}

fn err(status: StatusCode, msg: impl Into<String>) -> (StatusCode, Json<Value>) {
    (status, Json(json!({"error": msg.into()})))
}

async fn with_app<T, F>(id: &str, f: F) -> Result<T, (StatusCode, Json<Value>)>
where
    F: FnOnce(&McpAppConfig, &mut Session) -> Result<T, String> + Send + 'static,
    T: Send + 'static,
{
    let app = configured()
        .into_iter()
        .find(|a| a.id == id)
        .ok_or_else(|| err(StatusCode::NOT_FOUND, format!("unknown MCP app '{id}'")))?;
    let work = tokio::task::spawn_blocking(move || {
        let mut s = Session::spawn(&app)?;
        f(&app, &mut s)
    });
    match tokio::time::timeout(Duration::from_secs(10), work).await {
        Ok(Ok(r)) => r.map_err(|e| err(StatusCode::BAD_GATEWAY, e)),
        Ok(Err(e)) => Err(err(StatusCode::BAD_GATEWAY, format!("mcp task: {e}"))),
        Err(_) => Err(err(
            StatusCode::GATEWAY_TIMEOUT,
            "MCP app timed out after 10s",
        )),
    }
}

pub async fn list_apps() -> Json<Value> {
    Json(json!({"items": configured().iter()
        .map(|a| json!({"id": a.id, "name": a.name}))
        .collect::<Vec<_>>()}))
}

pub async fn app_ui(Path(id): Path<String>) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let out = with_app(&id, |_app, s| {
        let tools = s.call("tools/list", json!({}))?;
        let list = tools["tools"].as_array().cloned().unwrap_or_default();
        let uri = list
            .iter()
            .find_map(|t| t["_meta"]["ui"]["resourceUri"].as_str())
            .ok_or("app declares no MCP Apps ui resource")?
            .to_string();
        let res = s.call("resources/read", json!({"uri": uri}))?;
        let content = res["contents"]
            .as_array()
            .and_then(|a| a.first())
            .cloned()
            .ok_or("ui resource empty")?;
        Ok(json!({
            "uri": uri,
            "mime": content["mimeType"].as_str().unwrap_or("text/html;profile=mcp-app"),
            "html": content["text"].as_str().unwrap_or(""),
            "tools": list.iter().map(|t| json!({
                "name": t["name"], "description": t["description"],
                "mutating": is_mutating(t)})).collect::<Vec<_>>(),
        }))
    })
    .await?;
    Ok(Json(out))
}

pub async fn app_tool_call(
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let name = body["name"].as_str().unwrap_or("").to_string();
    if name.is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "tool name required"));
    }
    let args = body.get("arguments").cloned().unwrap_or_else(|| json!({}));
    let approved = body["approved"].as_bool().unwrap_or(false);
    let out = with_app(&id, move |_app, s| {
        // Resolve mutating from the app's own tool declaration.
        let tools = s.call("tools/list", json!({}))?;
        let tool = tools["tools"]
            .as_array()
            .and_then(|a| a.iter().find(|t| t["name"].as_str() == Some(&name)))
            .cloned()
            .ok_or_else(|| format!("unknown tool '{name}'"))?;
        if is_mutating(&tool) && !approved {
            return Err(format!("approval_required: tool '{name}' is mutating"));
        }
        s.call("tools/call", json!({"name": name, "arguments": args}))
    })
    .await
    .map_err(|(status, Json(v))| {
        if v["error"]
            .as_str()
            .is_some_and(|e| e.starts_with("approval_required"))
        {
            err(
                StatusCode::FORBIDDEN,
                v["error"].as_str().unwrap().to_string(),
            )
        } else {
            (status, Json(v))
        }
    })?;
    Ok(Json(json!({"result": out})))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parse_config_and_mutating() {
        let apps = parse_apps(Some(
            r#"[{"id":"nip","name":"NIP","command":"/bin/app","args":["--stdio"],"env":{"A":"1"}},
                {"id":"bad id!","command":"x"}]"#,
        ));
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].args, vec!["--stdio"]);
        assert!(parse_apps(None).is_empty());
        assert!(parse_apps(Some("nope")).is_empty());
        assert!(!is_mutating(&json!({"name": "list_claims"})));
        assert!(!is_mutating(&json!({"name": "status"})));
        assert!(is_mutating(&json!({"name": "review_claim"})));
        assert!(is_mutating(&json!({"name": "frobnicate"}))); // fail closed
        assert!(!is_mutating(
            &json!({"name": "review_claim", "annotations": {"readOnlyHint": true}})
        ));
    }
}
