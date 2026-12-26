//! Wave A: RAXOR agent tool loop for the direct LLM executor.
//!
//! The provider (standalone OpenAI-compatible server, see
//! `llm.rs` / docs/LLM-PROVIDERS.md) is sent function definitions
//! and may answer with `tool_calls`; this module executes them
//! server-side and loops model -> tools -> model with bounded
//! turns/tool calls, a deterministic context-compaction policy,
//! per-turn usage events, and cancellation/timeout.
//!
//! Tools:
//! - Builtins `read`/`write`/`edit`/`grep`/`glob`/`bash`, executed
//!   only against the bound workspace/worktree root. Every path is
//!   resolved with `raxor_core::resolve_within` (canonical
//!   containment: `..` traversal and symlink escapes rejected).
//!   Read/write sizes and tool-result sizes are capped. `bash`
//!   runs `sh -c` with cwd = root and an environment allowlist.
//!   RSI R4: `bash` and MCP servers spawn through the sandboxed
//!   executor (`sandbox.rs`, docs/SANDBOX.md). With the default
//!   explicit `none` backend they remain ordinary child processes
//!   of raxor-server — an approved command can read/write outside
//!   the root with the server user's permissions and reach the
//!   network. With `RAXOR_SANDBOX_BACKEND=auto|sandbox-exec|bwrap`
//!   the filesystem allowlist (root + per-run tmp), network policy
//!   (deny by default), env allowlist, and quotas are enforced by
//!   the OS backend, and an unavailable backend refuses execution
//!   instead of falling back. Escape evidence is the L4 Mac gate.
//! - Stdio MCP servers from the profile's `llm_tools_json`
//!   (`mcp_servers: [{name, command, args, env}]`, env values are
//!   secret refs only). Tools are namespaced `mcp__<server>__<tool>`
//!   and classified conservatively: mutating (approval) unless the
//!   server annotates `readOnlyHint: true` without
//!   `destructiveHint`.
//!
//! Approvals reuse the durable machinery: the profile's approval
//! policy rules (`readOnly`/`mutating`/`shell` -> allow|approval|
//! deny; default readOnly=allow, mutating/shell=approval),
//! capability grants (session/workspace/conversation scoped,
//! `always_allow` creates one via the existing decision route),
//! and `approvals` rows decided through
//! `POST /api/v1/approvals/{id}/decision`. The loop task polls the
//! durable row (workflow runs go through `workflows::wait_for_gate`
//! so gate events/statuses match script handlers); approval wait
//! does not consume the execution deadline. Denied/timed-out calls
//! return an error tool result so the model can adapt; they never
//! execute.

use crate::db::{execute, fetch_one};
use crate::llm::{LlmConfig, LlmStreamEvent, LlmToolCall, LlmUsage};
use crate::AppState;
use raxor_core::{new_id, now_rfc3339, rfc3339_from_unix};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

pub const BUILTIN_TOOLS: [&str; 6] = ["read", "write", "edit", "grep", "glob", "bash"];

const MAX_READ_BYTES: u64 = 1024 * 1024;
const MAX_WRITE_BYTES: usize = 1024 * 1024;
const MAX_WALK_ENTRIES: usize = 20_000;
const MAX_BASH_OUTPUT_BYTES: usize = 256 * 1024;
const MCP_INIT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectClass {
    ReadOnly,
    Mutating,
    Shell,
}

impl EffectClass {
    pub fn rule_key(&self) -> &'static str {
        match self {
            EffectClass::ReadOnly => "readOnly",
            EffectClass::Mutating => "mutating",
            EffectClass::Shell => "shell",
        }
    }
    pub fn label(&self) -> &'static str {
        match self {
            EffectClass::ReadOnly => "read_only",
            EffectClass::Mutating => "mutating",
            EffectClass::Shell => "shell",
        }
    }
}

#[derive(Debug, Clone)]
pub struct McpServerConfig {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    /// (env var name, secret ref) — values are never stored.
    pub env: Vec<(String, String)>,
    pub enabled: bool,
}

#[derive(Debug, Clone)]
pub struct LlmToolsConfig {
    pub enabled: bool,
    pub builtin: Vec<String>,
    pub mcp_servers: Vec<McpServerConfig>,
    pub max_turns: usize,
    pub max_tool_calls: usize,
    pub context_budget_chars: usize,
    pub tool_result_max_chars: usize,
    pub bash_timeout_ms: u64,
    pub approval_timeout_secs: u64,
}

impl Default for LlmToolsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            builtin: BUILTIN_TOOLS.iter().map(|s| s.to_string()).collect(),
            mcp_servers: Vec::new(),
            max_turns: 25,
            max_tool_calls: 100,
            context_budget_chars: 200_000,
            tool_result_max_chars: 30_000,
            bash_timeout_ms: 120_000,
            approval_timeout_secs: 3600,
        }
    }
}

fn bounded_usize(
    obj: &serde_json::Map<String, Value>,
    key: &str,
    default: usize,
    range: std::ops::RangeInclusive<usize>,
) -> Result<usize, String> {
    match obj.get(key).filter(|v| !v.is_null()) {
        None => Ok(default),
        Some(v) => {
            let n = v
                .as_u64()
                .ok_or_else(|| format!("llm_tools.{key} must be a positive integer"))?
                as usize;
            if !range.contains(&n) {
                return Err(format!(
                    "llm_tools.{key} must be between {} and {} (got {n})",
                    range.start(),
                    range.end()
                ));
            }
            Ok(n)
        }
    }
}

/// Parse + validate `llm_tools_json` (object, JSON string, or
/// null/absent = defaults). Unknown keys/tools and plaintext MCP
/// env values are rejected so a typo cannot silently weaken or
/// leak. Also used at profile save time.
pub fn parse_tools_config(raw: Option<&Value>) -> Result<LlmToolsConfig, String> {
    let mut cfg = LlmToolsConfig::default();
    let Some(raw) = raw.filter(|v| !v.is_null()) else {
        return Ok(cfg);
    };
    let parsed;
    let raw = if let Some(text) = raw.as_str() {
        if text.trim().is_empty() {
            return Ok(cfg);
        }
        parsed = serde_json::from_str::<Value>(text)
            .map_err(|e| format!("llm_tools_json is not valid JSON: {e}"))?;
        &parsed
    } else {
        raw
    };
    let obj = raw
        .as_object()
        .ok_or_else(|| "llm_tools_json must be an object".to_string())?;
    for key in obj.keys() {
        if !matches!(
            key.as_str(),
            "enabled"
                | "builtin"
                | "mcp_servers"
                | "mcpServers"
                | "max_turns"
                | "max_tool_calls"
                | "context_budget_chars"
                | "tool_result_max_chars"
                | "bash_timeout_ms"
                | "approval_timeout_secs"
        ) {
            return Err(format!("unknown llm_tools key: {key}"));
        }
    }
    if let Some(enabled) = obj.get("enabled").filter(|v| !v.is_null()) {
        cfg.enabled = enabled
            .as_bool()
            .ok_or_else(|| "llm_tools.enabled must be a boolean".to_string())?;
    }
    if let Some(builtin) = obj.get("builtin").filter(|v| !v.is_null()) {
        cfg.builtin = match builtin {
            Value::String(s) if s == "all" => BUILTIN_TOOLS.iter().map(|s| s.to_string()).collect(),
            Value::String(s) if s == "none" => Vec::new(),
            Value::Array(items) => {
                let mut names = Vec::new();
                for item in items {
                    let name = item
                        .as_str()
                        .ok_or_else(|| "llm_tools.builtin entries must be strings".to_string())?;
                    if !BUILTIN_TOOLS.contains(&name) {
                        return Err(format!(
                            "unknown builtin tool {name:?} (known: {})",
                            BUILTIN_TOOLS.join(", ")
                        ));
                    }
                    if !names.iter().any(|n: &String| n == name) {
                        names.push(name.to_string());
                    }
                }
                names
            }
            _ => return Err("llm_tools.builtin must be an array, \"all\", or \"none\"".into()),
        };
    }
    if let Some(servers) = obj
        .get("mcp_servers")
        .or_else(|| obj.get("mcpServers"))
        .filter(|v| !v.is_null())
    {
        let items = servers
            .as_array()
            .ok_or_else(|| "llm_tools.mcp_servers must be an array".to_string())?;
        for item in items {
            let server = item
                .as_object()
                .ok_or_else(|| "llm_tools.mcp_servers entries must be objects".to_string())?;
            for key in server.keys() {
                if !matches!(
                    key.as_str(),
                    "name" | "command" | "args" | "env" | "enabled"
                ) {
                    return Err(format!("unknown llm_tools.mcp_servers key: {key}"));
                }
            }
            let name = server["name"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "mcp server name is required".to_string())?
                .to_string();
            if !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            {
                return Err(format!(
                    "mcp server name {name:?} must be [A-Za-z0-9_-]+ (it namespaces tool names)"
                ));
            }
            if cfg.mcp_servers.iter().any(|s| s.name == name) {
                return Err(format!("duplicate mcp server name {name:?}"));
            }
            let command = server["command"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("mcp server {name}: command is required"))?
                .to_string();
            let mut args = Vec::new();
            if let Some(raw_args) = server.get("args").filter(|v| !v.is_null()) {
                for arg in raw_args
                    .as_array()
                    .ok_or_else(|| format!("mcp server {name}: args must be an array"))?
                {
                    args.push(
                        arg.as_str()
                            .ok_or_else(|| format!("mcp server {name}: args must be strings"))?
                            .to_string(),
                    );
                }
            }
            let mut env = Vec::new();
            if let Some(raw_env) = server.get("env").filter(|v| !v.is_null()) {
                let raw_env = raw_env
                    .as_object()
                    .ok_or_else(|| format!("mcp server {name}: env must be an object"))?;
                for (var, value) in raw_env {
                    let value = value.as_str().ok_or_else(|| {
                        format!("mcp server {name}: env.{var} must be a secret ref string")
                    })?;
                    // Secret refs only: env:NAME or bare NAME naming a
                    // server environment variable. A value with any
                    // other shape (a pasted key) is rejected.
                    crate::llm::validate_secret_ref_format(value).map_err(|_| {
                        format!(
                            "mcp server {name}: env.{var} must be a secret reference \
                             (env:NAME), never a plaintext value"
                        )
                    })?;
                    env.push((var.clone(), value.to_string()));
                }
            }
            let enabled = match server.get("enabled").filter(|v| !v.is_null()) {
                None => true,
                Some(v) => v
                    .as_bool()
                    .ok_or_else(|| format!("mcp server {name}: enabled must be a boolean"))?,
            };
            cfg.mcp_servers.push(McpServerConfig {
                name,
                command,
                args,
                env,
                enabled,
            });
        }
    }
    cfg.max_turns = bounded_usize(obj, "max_turns", cfg.max_turns, 1..=100)?;
    cfg.max_tool_calls = bounded_usize(obj, "max_tool_calls", cfg.max_tool_calls, 1..=500)?;
    cfg.context_budget_chars = bounded_usize(
        obj,
        "context_budget_chars",
        cfg.context_budget_chars,
        4_000..=2_000_000,
    )?;
    cfg.tool_result_max_chars = bounded_usize(
        obj,
        "tool_result_max_chars",
        cfg.tool_result_max_chars,
        1_000..=200_000,
    )?;
    cfg.bash_timeout_ms = bounded_usize(
        obj,
        "bash_timeout_ms",
        cfg.bash_timeout_ms as usize,
        1_000..=600_000,
    )? as u64;
    cfg.approval_timeout_secs = bounded_usize(
        obj,
        "approval_timeout_secs",
        cfg.approval_timeout_secs as usize,
        10..=86_400,
    )? as u64;
    Ok(cfg)
}

pub fn tools_config_from_profile(profile: &Value) -> Result<LlmToolsConfig, String> {
    parse_tools_config(profile.get("llm_tools_json"))
}

/// Canonical bound root for a workspace/worktree pair, when bound
/// and accessible. `None` = builtin tools are not offered (the
/// binding is the authorization grant, as for workspace file
/// handlers); MCP tools may still be offered.
pub async fn bound_root(
    st: &AppState,
    workspace_id: Option<&str>,
    worktree_id: Option<&str>,
) -> Option<PathBuf> {
    let root_path = if let Some(wt) = worktree_id.filter(|s| !s.is_empty()) {
        fetch_one(
            &st.pool,
            "SELECT root_path FROM workspace_worktrees WHERE id = ?",
            &[json!(wt)],
        )
        .await
        .ok()
        .flatten()
        .and_then(|r| r["root_path"].as_str().map(str::to_string))
    } else if let Some(ws) = workspace_id.filter(|s| !s.is_empty()) {
        fetch_one(
            &st.pool,
            "SELECT root_path FROM workspaces WHERE id = ?",
            &[json!(ws)],
        )
        .await
        .ok()
        .flatten()
        .and_then(|r| r["root_path"].as_str().map(str::to_string))
    } else {
        None
    }?;
    let root = std::fs::canonicalize(&root_path).ok()?;
    root.is_dir().then_some(root)
}

#[derive(Debug, Clone)]
enum ToolKind {
    Builtin(String),
    Mcp { server: String, remote_name: String },
}

#[derive(Debug, Clone)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    pub effect: EffectClass,
    pub capability: String,
    kind: ToolKind,
}

impl ToolDef {
    fn provider_json(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": self.name,
                "description": self.description,
                "parameters": self.parameters,
            },
        })
    }
}

fn builtin_def(name: &str) -> ToolDef {
    let (description, parameters, effect, capability) = match name {
        "read" => (
            "Read a UTF-8 text file inside the bound workspace (path is workspace-relative), \
             or list a directory. Lines are numbered; use offset/limit for large files.",
            json!({"type": "object", "properties": {
                "path": {"type": "string", "description": "Workspace-relative file or directory path"},
                "offset": {"type": "integer", "description": "First line to return (1-based, default 1)"},
                "limit": {"type": "integer", "description": "Max lines to return (default 2000)"},
            }, "required": ["path"]}),
            EffectClass::ReadOnly,
            "fs.read",
        ),
        "write" => (
            "Write a whole UTF-8 text file inside the bound workspace, creating parent \
             directories. Overwrites any existing file. Requires approval.",
            json!({"type": "object", "properties": {
                "path": {"type": "string", "description": "Workspace-relative file path"},
                "content": {"type": "string", "description": "Full file content"},
            }, "required": ["path", "content"]}),
            EffectClass::Mutating,
            "fs.write",
        ),
        "edit" => (
            "Replace an exact text occurrence in a workspace file. old_text must occur \
             exactly once unless replace_all is true. Requires approval.",
            json!({"type": "object", "properties": {
                "path": {"type": "string", "description": "Workspace-relative file path"},
                "old_text": {"type": "string"},
                "new_text": {"type": "string"},
                "replace_all": {"type": "boolean", "description": "Replace every occurrence (default false)"},
            }, "required": ["path", "old_text", "new_text"]}),
            EffectClass::Mutating,
            "fs.write",
        ),
        "grep" => (
            "Search workspace files for a literal substring (not a regex). Returns \
             path:line: text matches. Skips .git and binary files.",
            json!({"type": "object", "properties": {
                "pattern": {"type": "string", "description": "Literal text to find"},
                "path": {"type": "string", "description": "Workspace-relative file/dir to search (default: whole workspace)"},
                "glob": {"type": "string", "description": "Only files whose relative path matches this glob (e.g. **/*.rs)"},
                "case_insensitive": {"type": "boolean"},
                "max_results": {"type": "integer", "description": "Default 100, max 500"},
            }, "required": ["pattern"]}),
            EffectClass::ReadOnly,
            "fs.read",
        ),
        "glob" => (
            "List workspace files whose relative path matches a glob pattern \
             (** crosses directories, * and ? stay within a segment).",
            json!({"type": "object", "properties": {
                "pattern": {"type": "string", "description": "e.g. src/**/*.rs"},
                "path": {"type": "string", "description": "Workspace-relative directory to start from (default: root)"},
            }, "required": ["pattern"]}),
            EffectClass::ReadOnly,
            "fs.read",
        ),
        _ => (
            "Run a shell command with `sh -c` in the bound workspace root, through the \
             sandboxed executor (backend/policy in the Workspace dialog; default backend \
             none = not OS-sandboxed, sandboxed backends confine writes to the workspace \
             + tmp and deny network by default). Environment is an allowlist \
             (PATH/HOME/LANG/TZ/USER/SHELL/TERM + RAXOR_WORKSPACE). Requires approval.",
            json!({"type": "object", "properties": {
                "command": {"type": "string"},
                "timeout_ms": {"type": "integer", "description": "Capped by profile config"},
            }, "required": ["command"]}),
            EffectClass::Shell,
            "shell.exec",
        ),
    };
    ToolDef {
        name: name.to_string(),
        description: description.to_string(),
        parameters,
        effect,
        capability: capability.to_string(),
        kind: ToolKind::Builtin(name.to_string()),
    }
}

// ---------- stdio MCP client ----------

struct McpClient {
    /// Executor guard: holds the per-run sandbox tmp dir for the
    /// server's lifetime (removed on drop).
    _sandbox: crate::sandbox::PreparedCommand,
    child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    lines: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    next_id: i64,
    server_name: String,
}

impl McpClient {
    async fn spawn(
        config: &McpServerConfig,
        cwd: &Path,
        root: Option<&Path>,
        policy: &crate::sandbox::SandboxPolicy,
    ) -> Result<(Self, Vec<Value>), String> {
        // RSI R4: MCP servers spawn through the sandboxed
        // executor; declared env is secret refs only, resolved
        // here and passed as the caller env allowlist.
        let mut declared_env: Vec<(String, String)> = Vec::new();
        for (var, secret_ref) in &config.env {
            let value = crate::llm::resolve_secret_ref(Some(secret_ref))
                .map_err(|e| format!("mcp server {}: env.{var}: {e}", config.name))?;
            if let Some(value) = value {
                declared_env.push((var.clone(), value));
            }
        }
        let mut prepared = crate::sandbox::SandboxExecutor::new(policy.clone())
            .prepare(&crate::sandbox::ExecutionRequest {
                kind: crate::sandbox::ExecutionKind::McpServer,
                program: config.command.clone(),
                args: config.args.clone(),
                cwd: cwd.to_path_buf(),
                env: declared_env,
                fs: crate::sandbox::FsAccess {
                    // No bound root: only the executor tmp dir is
                    // writable (never the whole system temp dir).
                    read_write: root.map(|r| vec![r.to_path_buf()]).unwrap_or_default(),
                    read_only: vec![],
                },
                network_declared: false,
                timeout_ms: None,
                max_output_bytes: None,
            })
            .map_err(|e| format!("mcp server {}: {e}", config.name))?;
        prepared
            .command
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::inherit())
            .kill_on_drop(true);
        let mut child = prepared.command.spawn().map_err(|e| {
            format!(
                "mcp server {}: failed to spawn {:?}: {e} — check the command is \
                 installed and on PATH where raxor-server runs",
                config.name, config.command
            )
        })?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let mut client = McpClient {
            _sandbox: prepared,
            child,
            stdin,
            lines: BufReader::new(stdout).lines(),
            next_id: 0,
            server_name: config.name.clone(),
        };
        client
            .request(
                "initialize",
                json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": {"name": "raxor", "version": env!("CARGO_PKG_VERSION")},
                }),
                MCP_INIT_TIMEOUT,
            )
            .await?;
        client
            .notify("notifications/initialized", json!({}))
            .await?;
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..10 {
            let params = match &cursor {
                Some(c) => json!({"cursor": c}),
                None => json!({}),
            };
            let result = client
                .request("tools/list", params, MCP_INIT_TIMEOUT)
                .await?;
            if let Some(items) = result["tools"].as_array() {
                tools.extend(items.iter().cloned());
            }
            cursor = result["nextCursor"].as_str().map(str::to_string);
            if cursor.is_none() {
                break;
            }
        }
        Ok((client, tools))
    }

    async fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        let line = json!({"jsonrpc": "2.0", "method": method, "params": params}).to_string();
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| format!("mcp server {}: write failed: {e}", self.server_name))?;
        self.stdin.write_all(b"\n").await.ok();
        self.stdin.flush().await.ok();
        Ok(())
    }

    async fn request(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        self.next_id += 1;
        let id = self.next_id;
        let line =
            json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string();
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| format!("mcp server {}: write failed: {e}", self.server_name))?;
        self.stdin.write_all(b"\n").await.ok();
        self.stdin.flush().await.ok();
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(format!(
                    "mcp server {}: {method} timed out after {}s",
                    self.server_name,
                    timeout.as_secs()
                ));
            }
            let next = tokio::time::timeout(remaining, self.lines.next_line()).await;
            let line = match next {
                Ok(Ok(Some(line))) => line,
                Ok(Ok(None)) => {
                    return Err(format!(
                        "mcp server {}: process exited while waiting for {method}",
                        self.server_name
                    ))
                }
                Ok(Err(e)) => {
                    return Err(format!("mcp server {}: read failed: {e}", self.server_name))
                }
                Err(_) => continue,
            };
            let Ok(message) = serde_json::from_str::<Value>(line.trim()) else {
                continue; // server log noise on stdout; not a response
            };
            if message["id"].as_i64() != Some(id) {
                continue; // notification or another request's reply
            }
            if !message["error"].is_null() {
                let detail = message["error"]["message"]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| message["error"].to_string());
                return Err(format!(
                    "mcp server {}: {method} error: {detail}",
                    self.server_name
                ));
            }
            return Ok(message["result"].clone());
        }
    }

    async fn call_tool(
        &mut self,
        remote_name: &str,
        args: &Value,
        timeout: Duration,
    ) -> Result<(String, bool), String> {
        let result = self
            .request(
                "tools/call",
                json!({"name": remote_name, "arguments": args}),
                timeout,
            )
            .await?;
        let mut parts: Vec<String> = Vec::new();
        if let Some(content) = result["content"].as_array() {
            for item in content {
                match item["type"].as_str().unwrap_or("") {
                    "text" => {
                        if let Some(text) = item["text"].as_str() {
                            parts.push(text.to_string());
                        }
                    }
                    "resource" => {
                        if let Some(text) = item["resource"]["text"].as_str() {
                            parts.push(text.to_string());
                        }
                    }
                    other => parts.push(format!("[{other} content omitted]")),
                }
            }
        }
        if !result["structuredContent"].is_null() {
            parts.push(result["structuredContent"].to_string());
        }
        let text = if parts.is_empty() {
            result.to_string()
        } else {
            parts.join("\n")
        };
        Ok((text, result["isError"] == json!(true)))
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

/// Tools prepared for one run: definitions offered to the provider
/// plus live MCP clients. Dropping kills MCP child processes.
pub struct PreparedTools {
    pub defs: Vec<ToolDef>,
    pub root: Option<PathBuf>,
    /// RSI R4 executor policy for bash/MCP spawns in this run.
    pub sandbox: crate::sandbox::SandboxPolicy,
    /// Human-readable notes (e.g. builtins withheld: no root).
    pub notes: Vec<String>,
    mcp_clients: HashMap<String, Arc<tokio::sync::Mutex<McpClient>>>,
}

impl PreparedTools {
    pub fn is_empty(&self) -> bool {
        self.defs.is_empty()
    }
    pub fn provider_tools(&self) -> Vec<Value> {
        self.defs.iter().map(|d| d.provider_json()).collect()
    }
    pub fn tool_names(&self) -> Vec<String> {
        self.defs.iter().map(|d| d.name.clone()).collect()
    }
    fn def(&self, name: &str) -> Option<&ToolDef> {
        self.defs.iter().find(|d| d.name == name)
    }
}

fn sanitize_tool_name(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Build the toolset for a run. MCP spawn/initialize/list failures
/// are hard errors (fail visible): the user configured the server,
/// silently running without its tools would mislead the model.
/// Builtins are offered only with a bound root.
pub async fn prepare_tools(
    cfg: &LlmToolsConfig,
    root: Option<PathBuf>,
    sandbox: &crate::sandbox::SandboxPolicy,
) -> Result<PreparedTools, String> {
    let mut prepared = PreparedTools {
        defs: Vec::new(),
        root: root.clone(),
        sandbox: sandbox.clone(),
        notes: Vec::new(),
        mcp_clients: HashMap::new(),
    };
    if !cfg.enabled {
        prepared.notes.push("tools disabled on profile".into());
        return Ok(prepared);
    }
    if !cfg.builtin.is_empty() {
        if root.is_some() {
            for name in &cfg.builtin {
                prepared.defs.push(builtin_def(name));
            }
        } else {
            prepared
                .notes
                .push("builtin workspace tools not offered: no workspace/worktree bound".into());
        }
    }
    let cwd = root.clone().unwrap_or_else(std::env::temp_dir);
    for server in cfg.mcp_servers.iter().filter(|s| s.enabled) {
        let (client, tools) = McpClient::spawn(server, &cwd, root.as_deref(), sandbox).await?;
        for tool in &tools {
            let Some(remote_name) = tool["name"].as_str().filter(|n| !n.is_empty()) else {
                continue;
            };
            let mut name = format!(
                "mcp__{}__{}",
                sanitize_tool_name(&server.name),
                sanitize_tool_name(remote_name)
            );
            if prepared.def(&name).is_some() {
                let mut n = 2;
                while prepared.def(&format!("{name}_{n}")).is_some() {
                    n += 1;
                }
                name = format!("{name}_{n}");
            }
            let annotations = &tool["annotations"];
            let effect = if annotations["readOnlyHint"] == json!(true)
                && annotations["destructiveHint"] != json!(true)
            {
                EffectClass::ReadOnly
            } else {
                EffectClass::Mutating
            };
            let parameters = if tool["inputSchema"].is_object() {
                tool["inputSchema"].clone()
            } else {
                json!({"type": "object", "properties": {}})
            };
            prepared.defs.push(ToolDef {
                name,
                description: tool["description"]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("MCP tool {remote_name} from {}", server.name)),
                parameters,
                effect,
                capability: format!("mcp.{}.{}", server.name, remote_name),
                kind: ToolKind::Mcp {
                    server: server.name.clone(),
                    remote_name: remote_name.to_string(),
                },
            });
        }
        prepared.mcp_clients.insert(
            server.name.clone(),
            Arc::new(tokio::sync::Mutex::new(client)),
        );
    }
    Ok(prepared)
}

// ---------- builtin tool execution ----------

pub struct ToolOutcome {
    pub content: String,
    pub is_error: bool,
}

impl ToolOutcome {
    fn ok(content: String) -> Self {
        Self {
            content,
            is_error: false,
        }
    }
    fn err(content: String) -> Self {
        Self {
            content,
            is_error: true,
        }
    }
}

fn arg_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, ToolOutcome> {
    args[key]
        .as_str()
        .ok_or_else(|| ToolOutcome::err(format!("missing required string argument: {key}")))
}

fn resolve(root: &Path, candidate: &str) -> Result<PathBuf, ToolOutcome> {
    raxor_core::resolve_within(root, candidate).map_err(|e| {
        ToolOutcome::err(format!(
            "path {candidate:?} is not inside the bound workspace: {e}"
        ))
    })
}

fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join("/")
}

/// Glob match: `**` crosses `/`, `*`/`?` stay within a segment.
/// Segment-wise DP; patterns are model-supplied so keep it simple
/// and bounded.
pub fn glob_match(pattern: &str, path: &str) -> bool {
    fn segment_match(pattern: &[u8], text: &[u8]) -> bool {
        // Classic wildcard DP for one segment (* and ?).
        let mut dp = vec![vec![false; text.len() + 1]; pattern.len() + 1];
        dp[0][0] = true;
        for i in 1..=pattern.len() {
            if pattern[i - 1] == b'*' {
                dp[i][0] = dp[i - 1][0];
            }
        }
        for i in 1..=pattern.len() {
            for j in 1..=text.len() {
                dp[i][j] = match pattern[i - 1] {
                    b'*' => dp[i - 1][j] || dp[i][j - 1],
                    b'?' => dp[i - 1][j - 1],
                    c => c == text[j - 1] && dp[i - 1][j - 1],
                };
            }
        }
        dp[pattern.len()][text.len()]
    }
    let pat: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let seg: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    fn go(pat: &[&str], seg: &[&str]) -> bool {
        if pat.is_empty() {
            return seg.is_empty();
        }
        if pat[0] == "**" {
            // ** matches zero or more whole segments.
            return (0..=seg.len()).any(|skip| go(&pat[1..], &seg[skip..]));
        }
        if seg.is_empty() {
            return false;
        }
        segment_match(pat[0].as_bytes(), seg[0].as_bytes()) && go(&pat[1..], &seg[1..])
    }
    // A pattern without / matches the basename at any depth
    // (common agent expectation, e.g. "*.rs").
    if pat.len() == 1 && pat[0] != "**" {
        return seg
            .last()
            .map(|last| segment_match(pat[0].as_bytes(), last.as_bytes()))
            .unwrap_or(false);
    }
    go(&pat, &seg)
}

/// Walk files under `start` (inside root), never following
/// symlinked directories, skipping `.git`. Bounded; returns
/// (relative paths sorted, truncated flag).
fn walk_files(
    root: &Path,
    start: &Path,
    cancel: &AtomicBool,
) -> Result<(Vec<PathBuf>, bool), ToolOutcome> {
    let mut files = Vec::new();
    let mut stack = vec![start.to_path_buf()];
    let mut seen = 0usize;
    let mut truncated = false;
    while let Some(dir) = stack.pop() {
        if cancel.load(Ordering::SeqCst) {
            return Err(ToolOutcome::err("cancelled".into()));
        }
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) => {
                if dir == start {
                    return Err(ToolOutcome::err(format!(
                        "cannot list {}: {e}",
                        relative(root, &dir)
                    )));
                }
                continue;
            }
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > MAX_WALK_ENTRIES {
                truncated = true;
                break;
            }
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                if entry.file_name() == ".git" {
                    continue;
                }
                stack.push(path);
            } else if file_type.is_file() {
                files.push(path);
            } else if file_type.is_symlink() {
                // Count a symlink file only when its target stays
                // inside the root; never descend into linked dirs.
                if let Ok(resolved) = raxor_core::resolve_within(root, &path.to_string_lossy()) {
                    if resolved.is_file() {
                        files.push(path);
                    }
                }
            }
        }
        if truncated {
            break;
        }
    }
    files.sort();
    Ok((files, truncated))
}

fn read_text_capped(path: &Path, cap: u64) -> Result<(String, bool), ToolOutcome> {
    let meta = std::fs::metadata(path)
        .map_err(|e| ToolOutcome::err(format!("cannot stat {}: {e}", path.display())))?;
    if !meta.is_file() {
        return Err(ToolOutcome::err(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    let bytes = std::fs::read(path)
        .map_err(|e| ToolOutcome::err(format!("cannot read {}: {e}", path.display())))?;
    let truncated = bytes.len() as u64 > cap;
    let slice = &bytes[..bytes.len().min(cap as usize)];
    if slice.contains(&0) {
        return Err(ToolOutcome::err(format!(
            "{} looks binary (NUL bytes); refusing to return it as text",
            path.display()
        )));
    }
    Ok((String::from_utf8_lossy(slice).to_string(), truncated))
}

fn tool_read(root: &Path, args: &Value) -> ToolOutcome {
    let path_arg = match arg_str(args, "path") {
        Ok(p) => p,
        Err(e) => return e,
    };
    let path = match resolve(root, path_arg) {
        Ok(p) => p,
        Err(e) => return e,
    };
    if path.is_dir() {
        let mut names: Vec<String> = match std::fs::read_dir(&path) {
            Ok(entries) => entries
                .flatten()
                .map(|entry| {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                        format!("{name}/")
                    } else {
                        name
                    }
                })
                .collect(),
            Err(e) => return ToolOutcome::err(format!("cannot list {path_arg:?}: {e}")),
        };
        names.sort();
        let total = names.len();
        names.truncate(500);
        let mut out = format!("{} (directory, {total} entries)\n", relative(root, &path));
        out.push_str(&names.join("\n"));
        if total > 500 {
            out.push_str("\n[truncated: 500 of the entries shown]");
        }
        return ToolOutcome::ok(out);
    }
    let (text, truncated) = match read_text_capped(&path, MAX_READ_BYTES) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let lines: Vec<&str> = text.lines().collect();
    let offset = args["offset"].as_u64().unwrap_or(1).max(1) as usize;
    let limit = (args["limit"].as_u64().unwrap_or(2000) as usize).clamp(1, 5000);
    let start = offset - 1;
    if start >= lines.len() && !lines.is_empty() {
        return ToolOutcome::err(format!(
            "offset {offset} is past the end of {} ({} lines)",
            relative(root, &path),
            lines.len()
        ));
    }
    let mut out = String::new();
    for (i, line) in lines.iter().enumerate().skip(start).take(limit) {
        out.push_str(&format!("{}\t{}\n", i + 1, line));
    }
    if start + limit < lines.len() {
        out.push_str(&format!(
            "[{} more lines; read with offset={}]\n",
            lines.len() - (start + limit),
            start + limit + 1
        ));
    }
    if truncated {
        out.push_str(&format!(
            "[file truncated at {} bytes for this read]\n",
            MAX_READ_BYTES
        ));
    }
    if out.is_empty() {
        out = "(empty file)\n".into();
    }
    ToolOutcome::ok(out)
}

fn tool_write(root: &Path, args: &Value) -> ToolOutcome {
    let path_arg = match arg_str(args, "path") {
        Ok(p) => p,
        Err(e) => return e,
    };
    let content = match arg_str(args, "content") {
        Ok(c) => c,
        Err(e) => return e,
    };
    if content.len() > MAX_WRITE_BYTES {
        return ToolOutcome::err(format!(
            "content is {} bytes; write cap is {MAX_WRITE_BYTES}",
            content.len()
        ));
    }
    let path = match resolve(root, path_arg) {
        Ok(p) => p,
        Err(e) => return e,
    };
    if path.is_dir() {
        return ToolOutcome::err(format!("{path_arg:?} is a directory"));
    }
    if let Some(parent) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            return ToolOutcome::err(format!("cannot create parent directories: {e}"));
        }
        // Re-resolve after creating parents: a pre-existing symlink
        // component could have redirected the new dirs outside.
        match resolve(root, path_arg) {
            Ok(recheck) if recheck == path => {}
            Ok(_) => {
                return ToolOutcome::err(format!(
                    "path {path_arg:?} resolved differently after creating parents; refusing"
                ))
            }
            Err(e) => return e,
        }
    }
    let existed = path.exists();
    // Write via a sibling temp file + rename so a crash never
    // leaves a torn file. The temp name is inside the same
    // (contained) directory.
    let tmp = path.with_file_name(format!(
        ".raxor-write-{}",
        new_id().chars().take(8).collect::<String>()
    ));
    if let Err(e) = std::fs::write(&tmp, content) {
        return ToolOutcome::err(format!("cannot write {path_arg:?}: {e}"));
    }
    if let Err(e) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return ToolOutcome::err(format!("cannot write {path_arg:?}: {e}"));
    }
    ToolOutcome::ok(format!(
        "{} {} ({} bytes)",
        if existed { "overwrote" } else { "created" },
        relative(root, &path),
        content.len()
    ))
}

fn tool_edit(root: &Path, args: &Value) -> ToolOutcome {
    let path_arg = match arg_str(args, "path") {
        Ok(p) => p,
        Err(e) => return e,
    };
    let old_text = match arg_str(args, "old_text") {
        Ok(t) => t,
        Err(e) => return e,
    };
    let new_text = match arg_str(args, "new_text") {
        Ok(t) => t,
        Err(e) => return e,
    };
    if old_text.is_empty() {
        return ToolOutcome::err("old_text must not be empty".into());
    }
    let path = match resolve(root, path_arg) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let (text, truncated) = match read_text_capped(&path, 2 * MAX_READ_BYTES) {
        Ok(v) => v,
        Err(e) => return e,
    };
    if truncated {
        return ToolOutcome::err(format!(
            "{} is larger than the {}-byte edit cap",
            relative(root, &path),
            2 * MAX_READ_BYTES
        ));
    }
    let count = text.matches(old_text).count();
    let replace_all = args["replace_all"].as_bool().unwrap_or(false);
    if count == 0 {
        return ToolOutcome::err(format!(
            "old_text not found in {} (read the file first; whitespace must match exactly)",
            relative(root, &path)
        ));
    }
    if count > 1 && !replace_all {
        return ToolOutcome::err(format!(
            "old_text occurs {count} times in {}; add surrounding context or set replace_all",
            relative(root, &path)
        ));
    }
    let updated = if replace_all {
        text.replace(old_text, new_text)
    } else {
        text.replacen(old_text, new_text, 1)
    };
    if updated.len() > MAX_WRITE_BYTES {
        return ToolOutcome::err(format!(
            "edited file would be {} bytes; cap is {MAX_WRITE_BYTES}",
            updated.len()
        ));
    }
    let tmp = path.with_file_name(format!(
        ".raxor-edit-{}",
        new_id().chars().take(8).collect::<String>()
    ));
    if let Err(e) = std::fs::write(&tmp, &updated) {
        return ToolOutcome::err(format!("cannot write {path_arg:?}: {e}"));
    }
    if let Err(e) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return ToolOutcome::err(format!("cannot write {path_arg:?}: {e}"));
    }
    ToolOutcome::ok(format!(
        "edited {} ({count} replacement{})",
        relative(root, &path),
        if count == 1 { "" } else { "s" }
    ))
}

fn tool_glob(root: &Path, args: &Value, cancel: &AtomicBool) -> ToolOutcome {
    let pattern = match arg_str(args, "pattern") {
        Ok(p) => p,
        Err(e) => return e,
    };
    let start = match args["path"].as_str().filter(|s| !s.is_empty()) {
        Some(p) => match resolve(root, p) {
            Ok(p) => p,
            Err(e) => return e,
        },
        None => root.to_path_buf(),
    };
    if !start.is_dir() {
        return ToolOutcome::err(format!("{} is not a directory", relative(root, &start)));
    }
    let (files, truncated) = match walk_files(root, &start, cancel) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let mut matches: Vec<String> = files
        .iter()
        .map(|f| relative(root, f))
        .filter(|rel| glob_match(pattern, rel))
        .collect();
    matches.sort();
    let total = matches.len();
    matches.truncate(500);
    let mut out = matches.join("\n");
    if total == 0 {
        out = format!("no files match {pattern:?}");
    } else if total > 500 {
        out.push_str(&format!("\n[truncated: 500 of {total} matches shown]"));
    }
    if truncated {
        out.push_str(&format!(
            "\n[walk truncated at {MAX_WALK_ENTRIES} entries; narrow the path]"
        ));
    }
    ToolOutcome::ok(out)
}

fn tool_grep(root: &Path, args: &Value, cancel: &AtomicBool) -> ToolOutcome {
    let pattern = match arg_str(args, "pattern") {
        Ok(p) if !p.is_empty() => p,
        _ => return ToolOutcome::err("pattern must be a non-empty string".into()),
    };
    let case_insensitive = args["case_insensitive"].as_bool().unwrap_or(false);
    let needle = if case_insensitive {
        pattern.to_lowercase()
    } else {
        pattern.to_string()
    };
    let max_results = (args["max_results"].as_u64().unwrap_or(100) as usize).clamp(1, 500);
    let glob = args["glob"].as_str().filter(|s| !s.is_empty());
    let start = match args["path"].as_str().filter(|s| !s.is_empty()) {
        Some(p) => match resolve(root, p) {
            Ok(p) => p,
            Err(e) => return e,
        },
        None => root.to_path_buf(),
    };
    let files = if start.is_file() {
        vec![start.clone()]
    } else if start.is_dir() {
        match walk_files(root, &start, cancel) {
            Ok((files, _)) => files,
            Err(e) => return e,
        }
    } else {
        return ToolOutcome::err(format!("{} does not exist", relative(root, &start)));
    };
    let mut out: Vec<String> = Vec::new();
    for file in &files {
        if cancel.load(Ordering::SeqCst) {
            return ToolOutcome::err("cancelled".into());
        }
        let rel = relative(root, file);
        if let Some(glob) = glob {
            if !glob_match(glob, &rel) {
                continue;
            }
        }
        let Ok((text, _)) = read_text_capped(file, MAX_READ_BYTES) else {
            continue; // binary/unreadable: skipped, like grep -I
        };
        for (i, line) in text.lines().enumerate() {
            let haystack = if case_insensitive {
                line.to_lowercase()
            } else {
                line.to_string()
            };
            if haystack.contains(&needle) {
                let shown: String = line.chars().take(300).collect();
                out.push(format!("{rel}:{}: {shown}", i + 1));
                if out.len() >= max_results {
                    out.push(format!("[truncated at {max_results} matches]"));
                    return ToolOutcome::ok(out.join("\n"));
                }
            }
        }
    }
    if out.is_empty() {
        ToolOutcome::ok(format!("no matches for {pattern:?}"))
    } else {
        ToolOutcome::ok(out.join("\n"))
    }
}

async fn read_capped<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    cap: usize,
) -> (Vec<u8>, bool) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut truncated = false;
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => {
                if buf.len() < cap {
                    let take = (cap - buf.len()).min(n);
                    buf.extend_from_slice(&chunk[..take]);
                    if take < n {
                        truncated = true;
                    }
                } else {
                    truncated = true; // keep draining so the child never blocks
                }
            }
            Err(_) => break,
        }
    }
    (buf, truncated)
}

async fn tool_bash(
    root: &Path,
    args: &Value,
    cfg: &LlmToolsConfig,
    cancel: &AtomicBool,
    policy: &crate::sandbox::SandboxPolicy,
) -> ToolOutcome {
    let command = match arg_str(args, "command") {
        Ok(c) if !c.trim().is_empty() => c.to_string(),
        _ => return ToolOutcome::err("command must be a non-empty string".into()),
    };
    let requested_timeout_ms = args["timeout_ms"]
        .as_u64()
        .unwrap_or(cfg.bash_timeout_ms)
        .clamp(100, cfg.bash_timeout_ms);
    // RSI R4: spawn through the sandboxed executor (fail-closed
    // when policy requires a sandbox that is unavailable).
    let mut prepared = match crate::sandbox::SandboxExecutor::new(policy.clone()).prepare(
        &crate::sandbox::ExecutionRequest {
            kind: crate::sandbox::ExecutionKind::Bash,
            program: "sh".into(),
            args: vec!["-c".into(), command],
            cwd: root.to_path_buf(),
            env: vec![("RAXOR_WORKSPACE".into(), root.to_string_lossy().to_string())],
            fs: crate::sandbox::FsAccess {
                read_write: vec![root.to_path_buf()],
                read_only: vec![],
            },
            network_declared: false,
            timeout_ms: Some(requested_timeout_ms),
            max_output_bytes: Some(MAX_BASH_OUTPUT_BYTES as u64),
        },
    ) {
        Ok(prepared) => prepared,
        Err(e) => return ToolOutcome::err(e.to_string()),
    };
    let timeout_ms = prepared
        .effective_timeout_ms
        .unwrap_or(requested_timeout_ms);
    let output_cap = prepared
        .effective_max_output_bytes
        .map(|cap| cap as usize)
        .unwrap_or(MAX_BASH_OUTPUT_BYTES);
    prepared
        .command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    prepared.command.process_group(0);
    let mut child = match prepared.command.spawn() {
        Ok(c) => c,
        Err(e) => return ToolOutcome::err(format!("failed to spawn sh: {e}")),
    };
    let pid = child.id();
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let out_task = tokio::spawn(read_capped(stdout, output_cap));
    let err_task = tokio::spawn(read_capped(stderr, output_cap));
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut timed_out = false;
    let mut cancelled = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if cancel.load(Ordering::SeqCst) {
                    cancelled = true;
                } else if Instant::now() >= deadline {
                    timed_out = true;
                } else {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    continue;
                }
                // Kill the whole process group where possible so
                // grandchildren do not outlive the timeout; fall
                // back to killing the shell itself.
                #[cfg(unix)]
                if let Some(pid) = pid {
                    // killpg, never `/bin/kill -KILL -<pid>`: procps
                    // kill parses that as a signal spec and can
                    // signal our own process group (observed).
                    unsafe {
                        libc::killpg(pid as libc::pid_t, libc::SIGKILL);
                    }
                }
                let _ = child.kill().await;
                break child.wait().await.ok();
            }
            Err(e) => return ToolOutcome::err(format!("bash wait failed: {e}")),
        }
    };
    let (out_bytes, out_trunc) = out_task.await.unwrap_or_default();
    let (err_bytes, err_trunc) = err_task.await.unwrap_or_default();
    let mut content = String::new();
    let stdout_text = String::from_utf8_lossy(&out_bytes);
    let stderr_text = String::from_utf8_lossy(&err_bytes);
    if !stdout_text.is_empty() {
        content.push_str(&stdout_text);
        if out_trunc {
            content.push_str(&format!("\n[stdout truncated at {output_cap} bytes]"));
        }
    }
    if !stderr_text.is_empty() {
        if !content.is_empty() && !content.ends_with('\n') {
            content.push('\n');
        }
        content.push_str("[stderr]\n");
        content.push_str(&stderr_text);
        if err_trunc {
            content.push_str(&format!("\n[stderr truncated at {output_cap} bytes]"));
        }
    }
    let code = status.and_then(|s| s.code());
    if cancelled {
        content.push_str("\n[cancelled: command killed]");
        return ToolOutcome::err(content);
    }
    if timed_out {
        content.push_str(&format!(
            "\n[timed out after {timeout_ms}ms: command killed]"
        ));
        return ToolOutcome::err(content);
    }
    match code {
        Some(0) => {
            if content.is_empty() {
                content = "(no output, exit 0)".into();
            }
            ToolOutcome::ok(content)
        }
        Some(code) => {
            content.push_str(&format!("\n[exit code {code}]"));
            ToolOutcome::err(content)
        }
        None => {
            content.push_str("\n[terminated by signal]");
            ToolOutcome::err(content)
        }
    }
}

// ---------- approval gate (durable, reused machinery) ----------

/// Workflow anchors for gate/tool rows; `claim` lets the gate use
/// `workflows::wait_for_gate` (gate events + statuses identical to
/// script-handler approvals).
pub(crate) struct WorkflowGate {
    pub workflow_run_id: String,
    pub task_id: String,
    pub transition_execution_id: String,
    pub claim: crate::workflows::Claim,
    pub driver: Option<crate::acp_executor::DriverContext>,
}

pub struct GateContext {
    pub conversation_id: String,
    /// Chat run id, or provider run id for workflow tasks.
    pub run_id: String,
    pub workspace_id: Option<String>,
    pub worktree_id: Option<String>,
    /// Approval policy rules (readOnly/mutating/shell/network/
    /// extraDir -> allow|approval|deny) from the profile's policy.
    pub rules: Value,
    pub(crate) workflow: Option<WorkflowGate>,
}

/// Load the profile's approval-policy rules (latest revision);
/// missing policy falls back to the seeded defaults.
pub async fn load_approval_rules(st: &AppState, profile: &Value) -> Value {
    let policy_id = profile["approval_policy_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("default");
    let row = fetch_one(
        &st.pool,
        "SELECT rules_json FROM approval_policies WHERE id = ? \
         ORDER BY revision DESC LIMIT 1",
        &[json!(policy_id)],
    )
    .await
    .ok()
    .flatten();
    match row {
        Some(row) if row["rules_json"].is_object() => row["rules_json"].clone(),
        Some(row) => serde_json::from_str(row["rules_json"].as_str().unwrap_or("{}"))
            .unwrap_or_else(|_| json!({})),
        None => json!({"readOnly": "allow", "mutating": "approval", "shell": "approval"}),
    }
}

enum GateOutcome {
    Allowed {
        approval_id: Option<String>,
        auto: Option<&'static str>, // "policy" | "grant"
        waited: Duration,
    },
    Denied {
        approval_id: Option<String>,
        reason: String,
        waited: Duration,
    },
    Cancelled,
}

fn tool_title(def: &ToolDef, args: &Value) -> String {
    let detail = match &def.kind {
        ToolKind::Builtin(name) => match name.as_str() {
            "bash" => args["command"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(120)
                .collect(),
            _ => args["path"].as_str().unwrap_or("").to_string(),
        },
        ToolKind::Mcp {
            server,
            remote_name,
        } => format!("{server}: {remote_name}"),
    };
    if detail.is_empty() {
        def.name.clone()
    } else {
        format!("{} {}", def.name, detail)
    }
}

fn target_path_for(def: &ToolDef, args: &Value, root: Option<&Path>) -> Option<String> {
    match &def.kind {
        ToolKind::Builtin(name) if name == "bash" => root.map(|r| r.to_string_lossy().to_string()),
        ToolKind::Builtin(_) => {
            let path = args["path"].as_str()?;
            let root = root?;
            raxor_core::resolve_within(root, path)
                .ok()
                .map(|p| p.to_string_lossy().to_string())
        }
        ToolKind::Mcp { .. } => None,
    }
}

#[allow(clippy::too_many_arguments)]
async fn gate_tool(
    st: &AppState,
    gate: &GateContext,
    cfg: &LlmToolsConfig,
    def: &ToolDef,
    args: &Value,
    root: Option<&Path>,
    external_call_id: &str,
    cancel: &AtomicBool,
    events: &mpsc::Sender<LoopEvent>,
) -> GateOutcome {
    let default_rule = match def.effect {
        EffectClass::ReadOnly => "allow",
        _ => "approval",
    };
    let rule = gate.rules[def.effect.rule_key()]
        .as_str()
        .unwrap_or(default_rule);
    match rule {
        "allow" => {
            return GateOutcome::Allowed {
                approval_id: None,
                auto: Some("policy"),
                waited: Duration::ZERO,
            }
        }
        "deny" => {
            return GateOutcome::Denied {
                approval_id: None,
                reason: format!(
                    "approval policy denies {} tools ({}); the call was not executed",
                    def.effect.rule_key(),
                    def.name
                ),
                waited: Duration::ZERO,
            }
        }
        _ => {}
    }
    let target_path = target_path_for(def, args, root);
    if let Some(_grant) = crate::bridge::find_grant_scoped(
        st,
        "",
        Some(&gate.conversation_id),
        gate.workspace_id.as_deref(),
        &def.capability,
        target_path.as_deref(),
    )
    .await
    {
        let _ = events
            .send(LoopEvent::ApprovalAutoGranted {
                capability: def.capability.clone(),
                tool_name: def.name.clone(),
                target_path: target_path.clone(),
            })
            .await;
        return GateOutcome::Allowed {
            approval_id: None,
            auto: Some("grant"),
            waited: Duration::ZERO,
        };
    }
    // Durable approval row first, then wait on it — the same row
    // the approval card / queue / decision route operate on.
    let approval_id = new_id();
    let kind = match def.effect {
        EffectClass::ReadOnly => "read",
        EffectClass::Mutating => "edit",
        EffectClass::Shell => "execute",
    };
    let title = tool_title(def, args);
    let target_json = json!({
        "toolCall": {
            "toolCallId": external_call_id,
            "title": title,
            "kind": kind,
            "rawInput": args,
            "locations": target_path.as_ref().map(|p| json!([{"path": p}]))
                .unwrap_or_else(|| json!([])),
        },
        "options": [
            {"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"},
            {"optionId": "always_allow", "name": "Always allow", "kind": "allow_always"},
            {"optionId": "deny", "name": "Deny", "kind": "reject_once"},
        ],
        "path": target_path,
        "llmTool": {
            "name": def.name,
            "effect": def.effect.label(),
            "capability": def.capability,
        },
    });
    let expires_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
        + cfg.approval_timeout_secs as i64;
    let (wf_run, task_id, exec_id) = match &gate.workflow {
        Some(w) => (
            json!(w.workflow_run_id),
            json!(w.task_id),
            json!(w.transition_execution_id),
        ),
        None => (Value::Null, Value::Null, Value::Null),
    };
    let inserted = execute(
        &st.pool,
        "INSERT INTO approvals (id, conversation_id, session_id, run_id, \
         workflow_run_id, task_id, transition_execution_id, tool_call_id, \
         capability, target_json, workspace_id, worktree_id, status, \
         policy_revision, expires_at, created_at) \
         VALUES (?,?,NULL,?,?,?,?,?,?,?,?,?,'pending',1,?,?)",
        &[
            json!(approval_id),
            json!(gate.conversation_id),
            json!(gate.run_id),
            wf_run,
            task_id,
            exec_id,
            json!(external_call_id),
            json!(def.capability),
            json!(target_json.to_string()),
            gate.workspace_id
                .clone()
                .map(|w| json!(w))
                .unwrap_or(Value::Null),
            gate.worktree_id
                .clone()
                .map(|w| json!(w))
                .unwrap_or(Value::Null),
            json!(rfc3339_from_unix(expires_unix)),
            json!(now_rfc3339()),
        ],
    )
    .await;
    if let Err(e) = inserted {
        return GateOutcome::Denied {
            approval_id: None,
            reason: format!("could not persist approval request: {e}"),
            waited: Duration::ZERO,
        };
    }
    let _ = events
        .send(LoopEvent::ApprovalRequested {
            approval_id: approval_id.clone(),
            capability: def.capability.clone(),
            tool_name: def.name.clone(),
            title: title.clone(),
            target_path: target_path.clone(),
            args: args.clone(),
        })
        .await;
    let wait_start = Instant::now();
    let deadline = wait_start + Duration::from_secs(cfg.approval_timeout_secs);
    let outcome = if let Some(w) = &gate.workflow {
        match crate::workflows::wait_for_gate(
            st,
            &w.workflow_run_id,
            &w.claim,
            &gate.run_id,
            "approval",
            &approval_id,
            deadline,
            w.driver.as_ref(),
        )
        .await
        {
            crate::workflows::GateWait::Approved => GateOutcome::Allowed {
                approval_id: Some(approval_id.clone()),
                auto: None,
                waited: wait_start.elapsed(),
            },
            crate::workflows::GateWait::Denied => GateOutcome::Denied {
                approval_id: Some(approval_id.clone()),
                reason: format!("user denied approval for {}; not executed", def.name),
                waited: wait_start.elapsed(),
            },
            crate::workflows::GateWait::Cancelled => GateOutcome::Cancelled,
            crate::workflows::GateWait::TimedOut => GateOutcome::Denied {
                approval_id: Some(approval_id.clone()),
                reason: format!(
                    "approval for {} timed out after {}s; not executed",
                    def.name, cfg.approval_timeout_secs
                ),
                waited: wait_start.elapsed(),
            },
        }
    } else {
        // Chat: mark the run waiting_approval (the UI surfaces the
        // pending approval), poll the durable row. The AG-UI stream
        // stays open; the card decides via REST and the loop
        // continues in the same run — no resume run needed.
        let _ = execute(
            &st.pool,
            "UPDATE runs SET status='waiting_approval' WHERE id=? AND status='running'",
            &[json!(gate.run_id)],
        )
        .await;
        let outcome = loop {
            if cancel.load(Ordering::SeqCst) {
                break GateOutcome::Cancelled;
            }
            let row = fetch_one(
                &st.pool,
                "SELECT status, scope FROM approvals WHERE id = ?",
                &[json!(approval_id.clone())],
            )
            .await
            .ok()
            .flatten();
            match row.as_ref().and_then(|r| r["status"].as_str()) {
                Some("approved") => {
                    break GateOutcome::Allowed {
                        approval_id: Some(approval_id.clone()),
                        auto: None,
                        waited: wait_start.elapsed(),
                    }
                }
                Some("denied") => {
                    break GateOutcome::Denied {
                        approval_id: Some(approval_id.clone()),
                        reason: format!("user denied approval for {}; not executed", def.name),
                        waited: wait_start.elapsed(),
                    }
                }
                Some("expired") | Some("cancelled") => {
                    break GateOutcome::Denied {
                        approval_id: Some(approval_id.clone()),
                        reason: format!("approval for {} expired; not executed", def.name),
                        waited: wait_start.elapsed(),
                    }
                }
                _ => {}
            }
            // Run-level cancellation also settles the gate.
            let run_status = fetch_one(
                &st.pool,
                "SELECT status FROM runs WHERE id = ?",
                &[json!(gate.run_id.clone())],
            )
            .await
            .ok()
            .flatten()
            .and_then(|r| r["status"].as_str().map(str::to_string));
            if run_status.as_deref() == Some("cancel_requested") {
                break GateOutcome::Cancelled;
            }
            if Instant::now() >= deadline {
                let _ = execute(
                    &st.pool,
                    "UPDATE approvals SET status='expired' WHERE id=? AND status='pending'",
                    &[json!(approval_id.clone())],
                )
                .await;
                break GateOutcome::Denied {
                    approval_id: Some(approval_id.clone()),
                    reason: format!(
                        "approval for {} timed out after {}s; not executed",
                        def.name, cfg.approval_timeout_secs
                    ),
                    waited: wait_start.elapsed(),
                };
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        };
        let _ = execute(
            &st.pool,
            "UPDATE runs SET status='running' WHERE id=? AND status='waiting_approval'",
            &[json!(gate.run_id)],
        )
        .await;
        outcome
    };
    let decision = match &outcome {
        GateOutcome::Allowed { .. } => "approved",
        GateOutcome::Denied { .. } => "denied",
        GateOutcome::Cancelled => "cancelled",
    };
    let _ = events
        .send(LoopEvent::ApprovalDecided {
            approval_id,
            decision: decision.to_string(),
            tool_name: def.name.clone(),
        })
        .await;
    outcome
}

// ---------- deterministic context compaction ----------

fn message_chars(message: &Value) -> usize {
    let mut n = message["content"].as_str().map(|s| s.len()).unwrap_or(0);
    if let Some(calls) = message["tool_calls"].as_array() {
        for call in calls {
            n += call["function"]["arguments"]
                .as_str()
                .map(|s| s.len())
                .unwrap_or(0);
            n += call["function"]["name"]
                .as_str()
                .map(|s| s.len())
                .unwrap_or(0);
        }
    }
    n
}

/// Deterministic compaction (no LLM summary): when the estimated
/// context exceeds `budget_chars`, older tool results are replaced
/// by a labelled head excerpt, older prose is truncated with a
/// label, and — only if still over — oldest message groups
/// (assistant tool_calls + their tool results together, so pairing
/// never breaks) are dropped behind one labelled summary message.
/// System messages and the last 6 messages are never touched.
/// Returns a human-readable detail when compaction happened.
pub fn compact_messages(messages: &mut Vec<Value>, budget_chars: usize) -> Option<String> {
    let total: usize = messages.iter().map(message_chars).sum();
    if total <= budget_chars {
        return None;
    }
    let keep_tail = 6.min(messages.len());
    let head_end = messages.len() - keep_tail;
    let mut compacted_results = 0usize;
    let mut truncated = 0usize;
    // Tool results are compactable anywhere except the last two
    // (the freshest results the model is about to reason over);
    // prose truncation/dropping still respect the kept tail.
    let tool_positions: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, m)| m["role"] == "tool")
        .map(|(i, _)| i)
        .collect();
    let fresh_tools: std::collections::HashSet<usize> =
        tool_positions.iter().rev().take(2).copied().collect();
    for (index, message) in messages.iter_mut().enumerate() {
        if index >= head_end && !(message["role"] == "tool" && !fresh_tools.contains(&index)) {
            continue;
        }
        let role = message["role"].as_str().unwrap_or("");
        if role == "system" {
            continue;
        }
        let Some(content) = message["content"].as_str().map(str::to_string) else {
            continue;
        };
        if role == "tool" && content.len() > 400 {
            let head: String = content.chars().take(200).collect();
            message["content"] = json!(format!(
                "[raxor compaction: tool result {} compacted from {} chars]\n{head}…",
                message["name"].as_str().unwrap_or("tool"),
                content.len()
            ));
            compacted_results += 1;
        } else if content.len() > 1000 {
            let head: String = content.chars().take(500).collect();
            message["content"] = json!(format!(
                "{head}\n[raxor compaction: {role} message truncated from {} chars]",
                content.len()
            ));
            truncated += 1;
        }
    }
    let mut dropped = 0usize;
    loop {
        let total: usize = messages.iter().map(message_chars).sum();
        if total <= budget_chars {
            break;
        }
        // Find the oldest droppable group after any system prefix:
        // a lone message, or an assistant tool_calls message plus
        // its following tool results. Never touch the last 6.
        let first = messages
            .iter()
            .position(|m| m["role"] != "system")
            .unwrap_or(messages.len());
        if messages.len() - first <= keep_tail {
            break;
        }
        let mut group_end = first + 1;
        if messages[first]["tool_calls"].is_array() {
            while group_end < messages.len() && messages[group_end]["role"] == "tool" {
                group_end += 1;
            }
        }
        if messages.len() - group_end < keep_tail {
            break;
        }
        dropped += group_end - first;
        messages.drain(first..group_end);
    }
    if dropped > 0 {
        let insert_at = messages
            .iter()
            .position(|m| m["role"] != "system")
            .unwrap_or(messages.len());
        messages.insert(
            insert_at,
            json!({"role": "system", "content": format!(
                "[raxor compaction: {dropped} older message(s) dropped to fit the \
                 {budget_chars}-char context budget; compaction is deterministic \
                 truncation, not an LLM summary]"
            )}),
        );
    }
    if compacted_results == 0 && truncated == 0 && dropped == 0 {
        return None;
    }
    Some(format!(
        "context compacted to fit {budget_chars} chars: {compacted_results} tool \
         result(s) summarized, {truncated} message(s) truncated, {dropped} dropped"
    ))
}

// ---------- the loop ----------

#[derive(Debug, Clone)]
pub enum LoopEvent {
    Delta(String),
    ToolStarted {
        /// Unique per run/turn (provider ids repeat across turns).
        call_id: String,
        name: String,
        args: Value,
        effect: EffectClass,
    },
    ToolFinished {
        call_id: String,
        name: String,
        content: String,
        is_error: bool,
        approval_id: Option<String>,
    },
    ApprovalRequested {
        approval_id: String,
        capability: String,
        tool_name: String,
        title: String,
        target_path: Option<String>,
        args: Value,
    },
    ApprovalDecided {
        approval_id: String,
        decision: String,
        tool_name: String,
    },
    ApprovalAutoGranted {
        capability: String,
        tool_name: String,
        target_path: Option<String>,
    },
    Compaction {
        detail: String,
    },
    TurnUsage {
        turn: usize,
        usage: Option<LlmUsage>,
        model: Option<String>,
    },
}

#[derive(Debug)]
pub enum LoopError {
    Provider(String),
    Unsupported(String),
    Config(String),
    Cancelled,
    Timeout(String),
    IterationCap(String),
}

impl LoopError {
    pub fn message(&self) -> String {
        match self {
            LoopError::Provider(m)
            | LoopError::Unsupported(m)
            | LoopError::Config(m)
            | LoopError::Timeout(m)
            | LoopError::IterationCap(m) => m.clone(),
            LoopError::Cancelled => "run cancelled".into(),
        }
    }
    /// Workflow error class (existing llm_* classes + tool ones).
    pub fn error_class(&self) -> &'static str {
        match self {
            LoopError::Provider(_) => "llm_provider_error",
            LoopError::Unsupported(_) => "llm_unsupported",
            LoopError::Config(_) => "llm_config",
            LoopError::Cancelled => "cancelled",
            LoopError::Timeout(_) => "timeout",
            LoopError::IterationCap(_) => "llm_iteration_cap",
        }
    }
    pub fn retryable(&self) -> bool {
        matches!(self, LoopError::Provider(_))
    }
}

pub struct LoopOutcome {
    pub text: String,
    pub finish_reason: Option<String>,
    pub model: Option<String>,
    /// Aggregate usage; `Some` only when every turn reported a
    /// usage object (per-turn rows are recorded via TurnUsage).
    pub usage: Option<LlmUsage>,
    pub turns: usize,
    pub tool_call_row_ids: Vec<String>,
    pub approval_ids: Vec<String>,
    pub tool_records: Vec<Value>,
    pub compactions: usize,
}

pub struct LoopContext {
    pub st: AppState,
    pub cfg: LlmConfig,
    pub tools_cfg: LlmToolsConfig,
    pub prepared: PreparedTools,
    pub gate: GateContext,
    /// Execution deadline; approval waits extend it.
    pub deadline: Instant,
    pub cancel: Arc<AtomicBool>,
}

fn truncate_result(content: String, cap: usize) -> String {
    if content.chars().count() <= cap {
        return content;
    }
    let head: String = content.chars().take(cap).collect();
    format!(
        "{head}\n[tool result truncated at {cap} chars of {}]",
        content.chars().count()
    )
}

async fn record_tool_row(
    st: &AppState,
    gate: &GateContext,
    row_id: &str,
    def: &ToolDef,
    external_call_id: &str,
    args: &Value,
) {
    let (wf_run, task_id, exec_id) = match &gate.workflow {
        Some(w) => (
            json!(w.workflow_run_id),
            json!(w.task_id),
            json!(w.transition_execution_id),
        ),
        None => (Value::Null, Value::Null, Value::Null),
    };
    let _ = execute(
        &st.pool,
        "INSERT INTO tool_calls (id, task_id, workflow_run_id, \
         transition_execution_id, provider_run_id, tool_name, status, \
         arguments_json, external_call_id, created_at) \
         VALUES (?,?,?,?,?,?, 'running', ?, ?, ?) ON CONFLICT(id) DO NOTHING",
        &[
            json!(row_id),
            task_id,
            wf_run,
            exec_id,
            json!(gate.run_id),
            json!(def.name),
            json!(args.to_string()),
            json!(external_call_id),
            json!(now_rfc3339()),
        ],
    )
    .await;
}

async fn finish_tool_row(
    st: &AppState,
    row_id: &str,
    status: &str,
    result: &Value,
    approval_id: Option<&str>,
) {
    let _ = execute(
        &st.pool,
        "UPDATE tool_calls SET status = ?, result_json = ?, \
         approval_id = COALESCE(?, approval_id), completed_at = ? WHERE id = ?",
        &[
            json!(status),
            json!(result.to_string()),
            approval_id.map(|a| json!(a)).unwrap_or(Value::Null),
            json!(now_rfc3339()),
            json!(row_id),
        ],
    )
    .await;
}

/// Run the model->tools->model loop. Events stream to `events`
/// (text deltas, tool start/finish, approvals, compaction, usage);
/// the caller owns persistence of the assistant message / output
/// anchors and records per-turn usage from `TurnUsage`.
pub async fn run_loop(
    mut ctx: LoopContext,
    mut messages: Vec<Value>,
    events: mpsc::Sender<LoopEvent>,
) -> Result<LoopOutcome, LoopError> {
    let tools_offered = !ctx.prepared.is_empty();
    if tools_offered {
        let root_note = match &ctx.prepared.root {
            Some(root) => format!(
                "Bound workspace root: {}. File tool paths are workspace-relative; \
                 paths outside the root are rejected.",
                root.display()
            ),
            None => "No workspace is bound; only MCP tools are available.".into(),
        };
        let note = format!(
            "[raxor tools] You can call tools: {}. {root_note} Read-only tools run \
             immediately; mutating, shell, and MCP tools may require user approval — \
             a denied call returns an error result, adapt instead of retrying it \
             unchanged.",
            ctx.prepared.tool_names().join(", ")
        );
        let insert_at = if messages
            .first()
            .map(|m| m["role"] == "system")
            .unwrap_or(false)
        {
            1
        } else {
            0
        };
        messages.insert(insert_at, json!({"role": "system", "content": note}));
    }
    let mut outcome = LoopOutcome {
        text: String::new(),
        finish_reason: None,
        model: None,
        usage: None,
        turns: 0,
        tool_call_row_ids: Vec::new(),
        approval_ids: Vec::new(),
        tool_records: Vec::new(),
        compactions: 0,
    };
    let mut usage_turns: Vec<Option<LlmUsage>> = Vec::new();
    let mut total_tool_calls = 0usize;
    let max_turns = ctx.tools_cfg.max_turns;
    for turn in 1..=max_turns {
        if ctx.cancel.load(Ordering::SeqCst) {
            return Err(LoopError::Cancelled);
        }
        if Instant::now() >= ctx.deadline {
            return Err(LoopError::Timeout(format!(
                "LLM tool loop timed out: execution deadline exceeded before turn {turn}"
            )));
        }
        if let Some(detail) = compact_messages(&mut messages, ctx.tools_cfg.context_budget_chars) {
            outcome.compactions += 1;
            let _ = events.send(LoopEvent::Compaction { detail }).await;
        }
        outcome.turns = turn;
        let tools = if tools_offered {
            Some(ctx.prepared.provider_tools())
        } else {
            None
        };
        let (mut stream_rx, handle) =
            crate::llm::stream_chat_with_tools(&ctx.cfg, messages.clone(), tools)
                .map_err(LoopError::Config)?;
        let mut turn_text = String::new();
        // (usage, finish_reason, model, tool_calls) of this turn.
        type TurnDone = (
            Option<LlmUsage>,
            Option<String>,
            Option<String>,
            Vec<LlmToolCall>,
        );
        let mut done: Option<TurnDone> = None;
        loop {
            tokio::select! {
                event = stream_rx.recv() => {
                    match event {
                        Some(LlmStreamEvent::Delta(delta)) => {
                            turn_text.push_str(&delta);
                            let _ = events.send(LoopEvent::Delta(delta)).await;
                        }
                        Some(LlmStreamEvent::Done { usage, finish_reason, model, tool_calls }) => {
                            done = Some((usage, finish_reason, model, tool_calls));
                            break;
                        }
                        Some(LlmStreamEvent::Error(message)) => {
                            return Err(if message == crate::llm::TOOL_CALLS_UNSUPPORTED {
                                LoopError::Unsupported(message)
                            } else {
                                LoopError::Provider(message)
                            });
                        }
                        None => break,
                    }
                }
                _ = tokio::time::sleep(Duration::from_millis(100)) => {
                    if ctx.cancel.load(Ordering::SeqCst) {
                        handle.abort();
                        return Err(LoopError::Cancelled);
                    }
                    if Instant::now() >= ctx.deadline {
                        handle.abort();
                        return Err(LoopError::Timeout(format!(
                            "LLM provider at {} timed out: did not finish turn {turn} \
                             within the execution deadline",
                            ctx.cfg.base_url
                        )));
                    }
                }
            }
        }
        let Some((usage, finish_reason, model, tool_calls)) = done else {
            return Err(LoopError::Provider(
                "LLM provider stream ended without a result".into(),
            ));
        };
        usage_turns.push(usage);
        let _ = events
            .send(LoopEvent::TurnUsage {
                turn,
                usage,
                model: model.clone(),
            })
            .await;
        if model.is_some() {
            outcome.model = model;
        }
        outcome.finish_reason = finish_reason;
        outcome.text.push_str(&turn_text);
        if tool_calls.is_empty() {
            outcome.usage = aggregate_usage(&usage_turns);
            return Ok(outcome);
        }
        if turn == max_turns {
            return Err(LoopError::IterationCap(format!(
                "LLM tool loop hit the max_turns cap ({max_turns}) with the model \
                 still requesting tools ({}); raise llm_tools.max_turns on the \
                 profile or narrow the task. The pending calls were not executed.",
                tool_calls
                    .iter()
                    .map(|c| c.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        messages.push(json!({
            "role": "assistant",
            "content": if turn_text.is_empty() { Value::Null } else { json!(turn_text) },
            "tool_calls": tool_calls.iter().map(|call| json!({
                "id": call.id,
                "type": "function",
                "function": {"name": call.name, "arguments": call.arguments},
            })).collect::<Vec<_>>(),
        }));
        for call in &tool_calls {
            total_tool_calls += 1;
            if total_tool_calls > ctx.tools_cfg.max_tool_calls {
                return Err(LoopError::IterationCap(format!(
                    "LLM tool loop hit the max_tool_calls cap ({}) at {}; raise \
                     llm_tools.max_tool_calls on the profile or narrow the task",
                    ctx.tools_cfg.max_tool_calls, call.name
                )));
            }
            let unique_id = format!("{}-t{turn}-{}", ctx.gate.run_id, call.id);
            let args_value: Value = serde_json::from_str(&call.arguments)
                .unwrap_or_else(|_| json!({"_raw": call.arguments}));
            let def = ctx.prepared.def(&call.name).cloned();
            let (content, is_error, approval_id) = match &def {
                None => {
                    let _ = events
                        .send(LoopEvent::ToolStarted {
                            call_id: unique_id.clone(),
                            name: call.name.clone(),
                            args: args_value.clone(),
                            effect: EffectClass::Mutating,
                        })
                        .await;
                    (
                        format!(
                            "unknown tool {:?}; available tools: {}",
                            call.name,
                            ctx.prepared.tool_names().join(", ")
                        ),
                        true,
                        None,
                    )
                }
                Some(def) => {
                    let _ = events
                        .send(LoopEvent::ToolStarted {
                            call_id: unique_id.clone(),
                            name: def.name.clone(),
                            args: args_value.clone(),
                            effect: def.effect,
                        })
                        .await;
                    let row_id = new_id();
                    outcome.tool_call_row_ids.push(row_id.clone());
                    record_tool_row(&ctx.st, &ctx.gate, &row_id, def, &call.id, &args_value).await;
                    if !args_value.is_object() {
                        let content = format!(
                            "tool arguments must be a JSON object (got {})",
                            call.arguments.chars().take(200).collect::<String>()
                        );
                        finish_tool_row(
                            &ctx.st,
                            &row_id,
                            "failed",
                            &json!({"content": content, "is_error": true}),
                            None,
                        )
                        .await;
                        (content, true, None)
                    } else {
                        match gate_tool(
                            &ctx.st,
                            &ctx.gate,
                            &ctx.tools_cfg,
                            def,
                            &args_value,
                            ctx.prepared.root.as_deref(),
                            &call.id,
                            &ctx.cancel,
                            &events,
                        )
                        .await
                        {
                            GateOutcome::Cancelled => {
                                finish_tool_row(
                                    &ctx.st,
                                    &row_id,
                                    "cancelled",
                                    &json!({"content": "cancelled during approval", "is_error": true}),
                                    None,
                                )
                                .await;
                                return Err(LoopError::Cancelled);
                            }
                            GateOutcome::Denied {
                                approval_id,
                                reason,
                                waited,
                            } => {
                                ctx.deadline += waited;
                                if let Some(id) = &approval_id {
                                    outcome.approval_ids.push(id.clone());
                                }
                                finish_tool_row(
                                    &ctx.st,
                                    &row_id,
                                    "failed",
                                    &json!({"content": reason, "is_error": true,
                                            "approval_id": approval_id}),
                                    approval_id.as_deref(),
                                )
                                .await;
                                (reason, true, approval_id)
                            }
                            GateOutcome::Allowed {
                                approval_id,
                                auto,
                                waited,
                            } => {
                                ctx.deadline += waited;
                                if let Some(id) = &approval_id {
                                    outcome.approval_ids.push(id.clone());
                                }
                                if Instant::now() >= ctx.deadline {
                                    return Err(LoopError::Timeout(
                                        "LLM tool loop timed out: execution deadline \
                                         exceeded before executing a tool"
                                            .into(),
                                    ));
                                }
                                let result = execute_tool(
                                    &ctx.prepared,
                                    def,
                                    &args_value,
                                    &ctx.tools_cfg,
                                    &ctx.cancel,
                                )
                                .await;
                                if ctx.cancel.load(Ordering::SeqCst) {
                                    finish_tool_row(
                                        &ctx.st,
                                        &row_id,
                                        "cancelled",
                                        &json!({"content": result.content, "is_error": true}),
                                        approval_id.as_deref(),
                                    )
                                    .await;
                                    return Err(LoopError::Cancelled);
                                }
                                let content = truncate_result(
                                    result.content,
                                    ctx.tools_cfg.tool_result_max_chars,
                                );
                                finish_tool_row(
                                    &ctx.st,
                                    &row_id,
                                    if result.is_error {
                                        "failed"
                                    } else {
                                        "completed"
                                    },
                                    &json!({
                                        "content": content,
                                        "is_error": result.is_error,
                                        "approval_id": approval_id,
                                        "auto_approved": auto,
                                        "effect": def.effect.label(),
                                        "capability": def.capability,
                                    }),
                                    approval_id.as_deref(),
                                )
                                .await;
                                (content, result.is_error, approval_id)
                            }
                        }
                    }
                }
            };
            let _ = events
                .send(LoopEvent::ToolFinished {
                    call_id: unique_id.clone(),
                    name: call.name.clone(),
                    content: content.clone(),
                    is_error,
                    approval_id: approval_id.clone(),
                })
                .await;
            outcome.tool_records.push(json!({
                "name": call.name,
                "external_call_id": call.id,
                "is_error": is_error,
                "approval_id": approval_id,
            }));
            messages.push(json!({
                "role": "tool",
                "tool_call_id": call.id,
                "name": call.name,
                "content": content,
            }));
        }
    }
    unreachable!("loop returns on text turn or cap")
}

fn aggregate_usage(turns: &[Option<LlmUsage>]) -> Option<LlmUsage> {
    if turns.is_empty() || turns.iter().any(|u| u.is_none()) {
        return None;
    }
    let mut iter = turns.iter().flatten();
    let first = *iter.next()?;
    Some(iter.fold(first, |acc, u| acc.aggregate(Some(*u))))
}

async fn execute_tool(
    prepared: &PreparedTools,
    def: &ToolDef,
    args: &Value,
    cfg: &LlmToolsConfig,
    cancel: &AtomicBool,
) -> ToolOutcome {
    match &def.kind {
        ToolKind::Builtin(name) => {
            let Some(root) = &prepared.root else {
                return ToolOutcome::err("builtin tools require a bound workspace/worktree".into());
            };
            match name.as_str() {
                "read" => tool_read(root, args),
                "write" => tool_write(root, args),
                "edit" => tool_edit(root, args),
                "grep" => tool_grep(root, args, cancel),
                "glob" => tool_glob(root, args, cancel),
                "bash" => tool_bash(root, args, cfg, cancel, &prepared.sandbox).await,
                other => ToolOutcome::err(format!("unknown builtin tool {other:?}")),
            }
        }
        ToolKind::Mcp {
            server,
            remote_name,
        } => {
            let Some(client) = prepared.mcp_clients.get(server) else {
                return ToolOutcome::err(format!("mcp server {server} is not running"));
            };
            let timeout = Duration::from_millis(cfg.bash_timeout_ms.max(30_000));
            // Poll for cancellation while the call is in flight;
            // abandoning the future leaves the server to finish or
            // die with the client drop at loop end.
            let mut client = client.lock().await;
            let call = client.call_tool(remote_name, args, timeout);
            tokio::pin!(call);
            loop {
                tokio::select! {
                    result = &mut call => {
                        return match result {
                            Ok((content, is_error)) => ToolOutcome { content, is_error },
                            Err(e) => ToolOutcome::err(e),
                        };
                    }
                    _ = tokio::time::sleep(Duration::from_millis(100)) => {
                        if cancel.load(Ordering::SeqCst) {
                            return ToolOutcome::err("cancelled".into());
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tools_config_defaults_and_validation() {
        let cfg = parse_tools_config(None).unwrap();
        assert!(cfg.enabled);
        assert_eq!(cfg.builtin.len(), 6);
        assert_eq!(cfg.max_turns, 25);
        let cfg = parse_tools_config(Some(&json!({
            "enabled": false, "builtin": ["read", "grep"], "max_turns": 3,
            "mcp_servers": [{"name": "fs", "command": "mcp-fs", "args": ["--root", "."],
                             "env": {"TOKEN": "env:MY_TOKEN"}}],
        })))
        .unwrap();
        assert!(!cfg.enabled);
        assert_eq!(cfg.builtin, ["read", "grep"]);
        assert_eq!(cfg.mcp_servers[0].env[0].1, "env:MY_TOKEN");
        // Plaintext MCP env value rejected; unknown tool/key rejected.
        assert!(parse_tools_config(Some(&json!({
            "mcp_servers": [{"name": "x", "command": "c",
                             "env": {"TOKEN": "sk-live-123"}}],
        })))
        .is_err());
        assert!(parse_tools_config(Some(&json!({"builtin": ["fly"]}))).is_err());
        assert!(parse_tools_config(Some(&json!({"bogus": 1}))).is_err());
        assert!(parse_tools_config(Some(&json!({"max_turns": 0}))).is_err());
        assert!(parse_tools_config(Some(&json!({
            "mcp_servers": [{"name": "bad name!", "command": "c"}],
        })))
        .is_err());
    }

    #[test]
    fn glob_matching() {
        assert!(glob_match("**/*.rs", "src/main.rs"));
        assert!(glob_match("**/*.rs", "main.rs"));
        assert!(glob_match("src/**/*.rs", "src/a/b.rs"));
        assert!(!glob_match("src/*.rs", "src/a/b.rs"));
        assert!(glob_match("*.rs", "src/main.rs"));
        assert!(glob_match("src/?.rs", "src/a.rs"));
        assert!(!glob_match("**/*.rs", "src/main.toml"));
    }

    #[test]
    fn compaction_labels_and_keeps_tail_and_pairing() {
        let mut messages = vec![json!({"role": "system", "content": "sys"})];
        for i in 0..10 {
            messages.push(json!({"role": "assistant", "content": null,
                "tool_calls": [{"id": format!("c{i}"), "type": "function",
                    "function": {"name": "read", "arguments": "{}"}}]}));
            messages.push(json!({"role": "tool", "tool_call_id": format!("c{i}"),
                "name": "read", "content": "x".repeat(2000)}));
        }
        messages.push(json!({"role": "user", "content": "final question"}));
        let detail = compact_messages(&mut messages, 4000).expect("compaction happened");
        assert!(detail.contains("compacted"), "{detail}");
        let total: usize = messages.iter().map(message_chars).sum();
        assert!(total <= 4000 + 500, "total {total}");
        assert_eq!(messages[0]["content"], "sys");
        assert_eq!(messages.last().unwrap()["content"], "final question");
        // Pairing: every retained tool message's call id exists in
        // a preceding assistant tool_calls.
        let mut seen = std::collections::HashSet::new();
        for m in &messages {
            if let Some(calls) = m["tool_calls"].as_array() {
                for c in calls {
                    seen.insert(c["id"].as_str().unwrap().to_string());
                }
            }
            if m["role"] == "tool" {
                assert!(seen.contains(m["tool_call_id"].as_str().unwrap()));
            }
        }
        // Under budget: untouched.
        let mut small = vec![json!({"role": "user", "content": "hi"})];
        assert!(compact_messages(&mut small, 4000).is_none());
    }

    #[test]
    fn builtin_containment_and_edit() {
        let dir = std::env::temp_dir().join(format!("raxor-llm-tools-{}", new_id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/a.txt"), "hello\nworld\n").unwrap();
        let root = std::fs::canonicalize(&dir).unwrap();
        let cancel = AtomicBool::new(false);
        assert!(!tool_read(&root, &json!({"path": "src/a.txt"})).is_error);
        assert!(tool_read(&root, &json!({"path": "../escape"})).is_error);
        assert!(tool_read(&root, &json!({"path": "/etc/passwd"})).is_error);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc", root.join("link")).unwrap();
            assert!(tool_read(&root, &json!({"path": "link/passwd"})).is_error);
            assert!(tool_write(&root, &json!({"path": "link/evil", "content": "x"})).is_error);
        }
        assert!(!tool_write(&root, &json!({"path": "src/b.txt", "content": "new"})).is_error);
        assert!(
            !tool_edit(
                &root,
                &json!({"path": "src/a.txt", "old_text": "world", "new_text": "raxor"})
            )
            .is_error
        );
        assert_eq!(
            std::fs::read_to_string(root.join("src/a.txt")).unwrap(),
            "hello\nraxor\n"
        );
        let grep = tool_grep(&root, &json!({"pattern": "raxor"}), &cancel);
        assert!(grep.content.contains("src/a.txt:2"), "{}", grep.content);
        let glob = tool_glob(&root, &json!({"pattern": "**/*.txt"}), &cancel);
        assert!(glob.content.contains("src/a.txt"), "{}", glob.content);
        std::fs::remove_dir_all(&dir).ok();
    }
}
