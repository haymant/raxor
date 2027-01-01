//! Thin generic MCP Apps host (docs/MCP-APPS-HOST.md).
//! No app-specific code: operator configures stdio MCP servers in
//! RAXOR_MCP_APPS_JSON; we spawn per call, speak JSON-RPC, serve the
//! ui:// HTML resource and route tools/call with an approval gate
//! for mutating tools.
use crate::AppState;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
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
    pub status: String, // active | pending_review | disabled
    pub source: String, // env | manual | discovered
    pub repo_path: Option<String>,
    pub commit: Option<String>,
    pub source_hash: Option<String>,
}
impl McpAppConfig {
    fn to_json(&self) -> Value {
        json!({"id": self.id, "name": self.name, "command": self.command,
            "args": self.args, "env": self.env.iter().cloned().collect::<std::collections::BTreeMap<_,_>>(),
            "status": self.status, "source": self.source,
            "repo_path": self.repo_path, "commit": self.commit,
            "source_hash": self.source_hash})
    }
    fn from_json(it: &Value) -> Option<Self> {
        let id = it["id"].as_str()?.to_string();
        if !valid_id(&id) {
            return None;
        }
        Some(Self {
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
            status: it["status"].as_str().unwrap_or("pending_review").into(),
            source: it["source"].as_str().unwrap_or("manual").into(),
            repo_path: it["repo_path"].as_str().map(String::from),
            commit: it["commit"].as_str().map(String::from),
            source_hash: it["source_hash"].as_str().map(String::from),
            id,
        })
    }
}
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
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
            if !valid_id(&id) {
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
                status: "active".into(),
                source: "env".into(),
                repo_path: None,
                commit: None,
                source_hash: None,
                id,
            })
        })
        .collect()
}

fn configured() -> Vec<McpAppConfig> {
    parse_apps(std::env::var("RAXOR_MCP_APPS_JSON").ok().as_deref())
}

fn registry_path(state: &AppState) -> std::path::PathBuf {
    state.cfg.lake_dir.join("mcp-apps.json")
}
fn load_registry(state: &AppState) -> Vec<McpAppConfig> {
    let raw = std::fs::read_to_string(registry_path(state)).unwrap_or_default();
    serde_json::from_str::<Value>(&raw)
        .ok()
        .and_then(|v| v["items"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(McpAppConfig::from_json)
        .collect()
}
fn save_registry(state: &AppState, items: &[McpAppConfig]) -> Result<(), String> {
    let path = registry_path(state);
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(
        &tmp,
        json!({"items": items.iter().map(|a| a.to_json()).collect::<Vec<_>>()}).to_string(),
    )
    .map_err(|e| e.to_string())?;
    std::fs::rename(tmp, path).map_err(|e| e.to_string())
}
fn all_apps(state: &AppState) -> Vec<McpAppConfig> {
    let mut out = configured();
    for a in load_registry(state) {
        if !out.iter().any(|x| x.id == a.id) {
            out.push(a);
        }
    }
    out
}
/// Minimal app.toml parser: id/name/command strings, args array of
/// strings, [env] string table. {repo} expands to repo path.
pub fn parse_app_toml(raw: &str, repo: &std::path::Path) -> Option<McpAppConfig> {
    let mut kv = std::collections::BTreeMap::new();
    let mut env = Vec::new();
    let mut in_env = false;
    let mut args = Vec::new();
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line == "[env]" {
            in_env = true;
            continue;
        }
        if line.starts_with('[') {
            in_env = false;
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let (k, v) = (k.trim(), v.trim());
        let unq = |s: &str| {
            s.trim()
                .trim_matches('"')
                .trim_matches('\'')
                .replace("{repo}", &repo.display().to_string())
        };
        if in_env {
            env.push((k.to_string(), unq(v)));
        } else if k == "args" {
            args = v
                .trim_matches(|c| c == '[' || c == ']')
                .split(',')
                .map(&unq)
                .filter(|s| !s.is_empty())
                .collect();
        } else {
            kv.insert(k.to_string(), unq(v));
        }
    }
    let id = kv.get("id")?.clone();
    if !valid_id(&id) {
        return None;
    }
    let commit = Command::new("git")
        .args(["-C", &repo.display().to_string(), "rev-parse", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let mut h = Sha256::new();
    h.update(raw.as_bytes());
    Some(McpAppConfig {
        name: kv.get("name").cloned().unwrap_or_else(|| id.clone()),
        command: kv.get("command")?.clone(),
        args,
        env,
        status: "pending_review".into(),
        source: "discovered".into(),
        repo_path: Some(repo.display().to_string()),
        commit,
        source_hash: Some(hex::encode(h.finalize())),
        id,
    })
}
pub fn discover_in(repo: &std::path::Path) -> Vec<McpAppConfig> {
    let mut files = vec![repo.join("mcp-apps.toml"), repo.join("app/app.toml")];
    if let Ok(rd) = std::fs::read_dir(repo.join("apps")) {
        for e in rd.flatten() {
            files.push(e.path().join("app.toml"));
        }
    }
    files
        .iter()
        .filter_map(|f| {
            std::fs::read_to_string(f)
                .ok()
                .and_then(|raw| parse_app_toml(&raw, repo))
        })
        .collect()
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

async fn with_app<T, F>(state: &AppState, id: &str, f: F) -> Result<T, (StatusCode, Json<Value>)>
where
    F: FnOnce(&McpAppConfig, &mut Session) -> Result<T, String> + Send + 'static,
    T: Send + 'static,
{
    let app = all_apps(state)
        .into_iter()
        .find(|a| a.id == id)
        .ok_or_else(|| err(StatusCode::NOT_FOUND, format!("unknown MCP app '{id}'")))?;
    if app.status != "active" {
        return Err(err(
            StatusCode::FORBIDDEN,
            format!(
                "MCP app '{id}' is {} — confirm/activate it first",
                app.status
            ),
        ));
    }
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

/// Distribution setup delegate (docs/DISTRIBUTION.md): park or
/// activate an app discovered from a git source, pinning the
/// source commit + app.toml hash in the registry row. Upserts by
/// id — the distribution layer owns conflict detection, so this
/// is only called for non-conflicting or explicitly resolved
/// entries.
pub fn upsert_distribution_app(
    state: &AppState,
    detail: &Value,
    status: &str,
    commit: &str,
) -> Result<(), String> {
    let mut app = McpAppConfig::from_json(detail)
        .ok_or_else(|| "mcp detail missing id/command".to_string())?;
    app.status = status.into();
    app.source = "discovered".into();
    if app.commit.is_none() {
        app.commit = Some(commit.to_string());
    }
    let mut items = load_registry(state);
    match items.iter_mut().find(|a| a.id == app.id) {
        Some(existing) => *existing = app,
        None => items.push(app),
    }
    save_registry(state, &items)
}

pub fn set_distribution_app_status(state: &AppState, id: &str, status: &str) -> Result<(), String> {
    let mut items = load_registry(state);
    let app = items
        .iter_mut()
        .find(|a| a.id == id)
        .ok_or_else(|| format!("unknown MCP app '{id}'"))?;
    app.status = status.into();
    save_registry(state, &items)
}

pub fn remove_distribution_app(state: &AppState, id: &str) -> Result<(), String> {
    if configured().iter().any(|a| a.id == id) {
        return Err("env-configured app cannot be deleted".into());
    }
    let mut items = load_registry(state);
    items.retain(|a| a.id != id);
    save_registry(state, &items)
}

pub async fn list_apps(State(state): State<AppState>) -> Json<Value> {
    Json(json!({"items": all_apps(&state).iter()
        .map(|a| a.to_json()).collect::<Vec<_>>()}))
}
pub async fn create_app(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let mut app = McpAppConfig::from_json(&body)
        .ok_or_else(|| err(StatusCode::BAD_REQUEST, "id and command required"))?;
    app.status = "pending_review".into();
    app.source = "manual".into();
    let mut items = load_registry(&state);
    if all_apps(&state).iter().any(|a| a.id == app.id) {
        return Err(err(
            StatusCode::CONFLICT,
            format!("MCP app '{}' exists", app.id),
        ));
    }
    items.push(app.clone());
    save_registry(&state, &items).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(json!({"item": app.to_json(),
        "warning": "Operator command runs with server privileges; confirm to activate."})))
}
pub async fn discover_apps(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let path = body["path"].as_str().unwrap_or("");
    if path.is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "path required"));
    }
    let found = discover_in(std::path::Path::new(path));
    if found.is_empty() {
        return Err(err(
            StatusCode::NOT_FOUND,
            "no apps found (expected apps/<id>/app.toml, app/app.toml or mcp-apps.toml)",
        ));
    }
    let mut items = load_registry(&state);
    let mut added = vec![];
    for app in found {
        if all_apps(&state).iter().any(|a| a.id == app.id) || items.iter().any(|a| a.id == app.id) {
            continue;
        }
        added.push(app.to_json());
        items.push(app);
    }
    save_registry(&state, &items).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(json!({"items": added, "status": "pending_review"})))
}
pub async fn confirm_app(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    patch_status(&state, &id, "active")
}
fn patch_status(
    state: &AppState,
    id: &str,
    status: &str,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let mut items = load_registry(state);
    let app = items
        .iter_mut()
        .find(|a| a.id == id)
        .ok_or_else(|| err(StatusCode::NOT_FOUND, format!("unknown MCP app '{id}'")))?;
    app.status = status.into();
    let out = app.to_json();
    save_registry(state, &items).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(json!({"item": out})))
}
pub async fn update_app(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if let Some(st) = body["status"].as_str() {
        if !["active", "disabled", "pending_review"].contains(&st) {
            return Err(err(StatusCode::BAD_REQUEST, "bad status"));
        }
        return patch_status(&state, &id, st);
    }
    let mut items = load_registry(&state);
    let app = items
        .iter_mut()
        .find(|a| a.id == id)
        .ok_or_else(|| err(StatusCode::NOT_FOUND, format!("unknown MCP app '{id}'")))?;
    if let Some(v) = body["name"].as_str() {
        app.name = v.into();
    }
    if let Some(v) = body["command"].as_str() {
        app.command = v.into();
        app.status = "pending_review".into();
    }
    if let Some(a) = body["args"].as_array() {
        app.args = a
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect();
    }
    let out = app.to_json();
    save_registry(&state, &items).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(json!({"item": out})))
}
pub async fn delete_app(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if configured().iter().any(|a| a.id == id) {
        return Err(err(
            StatusCode::CONFLICT,
            "env-configured app cannot be deleted",
        ));
    }
    let mut items = load_registry(&state);
    let before = items.len();
    items.retain(|a| a.id != id);
    if items.len() == before {
        return Err(err(
            StatusCode::NOT_FOUND,
            format!("unknown MCP app '{id}'"),
        ));
    }
    save_registry(&state, &items).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(json!({"deleted": id})))
}

pub async fn app_ui(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let out = with_app(&state, &id, |_app, s| {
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
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let name = body["name"].as_str().unwrap_or("").to_string();
    if name.is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "tool name required"));
    }
    let args = body.get("arguments").cloned().unwrap_or_else(|| json!({}));
    let approved = body["approved"].as_bool().unwrap_or(false);
    let out = with_app(&state, &id, move |_app, s| {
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
        let app = parse_app_toml(
            "id=\"nip\"\nname=\"NIP\"\ncommand=\"{repo}/app/target/debug/raxor-nip-app\"\nargs=[\"--stdio\", \"--fixture\"]\n[env]\nUNSLOTH_BASE_URL=\"http://127.0.0.1:9\"\n",
            std::path::Path::new("/tmp/repo")).unwrap();
        assert_eq!(app.status, "pending_review");
        assert_eq!(app.command, "/tmp/repo/app/target/debug/raxor-nip-app");
        assert_eq!(app.args, vec!["--stdio", "--fixture"]);
        assert!(app.source_hash.is_some());
    }
}
