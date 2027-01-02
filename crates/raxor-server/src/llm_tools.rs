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
//! - Builtins `read`/`write`/`edit`/`patch`/`grep`/`glob`/`bash`, executed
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

pub const BUILTIN_TOOLS: [&str; 10] = [
    "read",
    "write",
    "edit",
    "patch",
    "grep",
    "glob",
    "bash",
    "recall",
    "delegate",
    "publish_artifact",
];
/// Default memory-aware effective window for local mode when the
/// profile gives no explicit effective window / memory budget.
/// The model's advertised window (e.g. 1M) is not a working
/// budget under a memory guard: KV for tens of thousands of
/// tokens already throttles oMLX prefill (LI 2026-12-28 logs:
/// 53k/1M shown, prefill throttled at a 28GB ceiling). 64k is a
/// default, not a hard cap — raise it per profile with
/// `effective_context_window_tokens` or a memory budget.
pub const LOCAL_EFFECTIVE_WINDOW_TOKENS: usize = 65_536;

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
    /// Whole-run execution deadline for chat runs (approval waits
    /// excluded). Workflow agent_task runs keep the transition
    /// timeout as their cap; autonomous reviser keeps its bound.
    pub execution_deadline_secs: u64,
    /// Single provider-turn timeout (one model response).
    pub per_turn_timeout_secs: u64,
    pub context_budget_chars: usize,
    /// True only when context_budget_chars was set explicitly;
    /// otherwise the window/trigger pair below governs.
    pub context_budget_explicit: bool,
    pub context_window_tokens: usize,
    /// Explicit memory-aware effective window (tokens). The
    /// compaction trigger / context ring use the effective
    /// window, never an advertised 1M the KV cache cannot hold.
    pub effective_context_window_tokens: Option<usize>,
    /// KV memory budget in GiB available for context (headroom
    /// above model weights under the memory guard). With
    /// `kv_kb_per_token` it derives the effective window.
    pub local_memory_budget_gb: Option<usize>,
    /// Approximate KV cache cost per token in KiB for this
    /// model/quantization (user-measured; no universal value).
    pub kv_kb_per_token: Option<usize>,
    pub compaction_trigger_percent: usize,
    pub compaction_enabled: bool,
    /// Transient provider-error retries per turn (backoff).
    pub max_retries: usize,
    /// Output tokens reserved from the context window when
    /// computing the compaction trigger (budget allocation).
    pub output_reserve_tokens: usize,
    pub tool_result_max_chars: usize,
    /// Local-server robustness (oMLX/MLX-LM/Ollama/LM Studio under
    /// a memory guard): smaller compaction trigger, chunked tool
    /// results, prefill watchdog/heartbeat, adaptive budget.
    /// Effective when set explicitly or the profile preset is a
    /// local server (see tools_config_from_profile).
    pub local_mode: bool,
    /// No-token watchdog: abort a turn that produced no token
    /// within this many seconds (0 = off). Distinct from the
    /// per-turn timeout, which bounds the whole response.
    pub prefill_watchdog_secs: u64,
    /// Emit a visible prefill/generating status this often while
    /// waiting (0 = off).
    pub heartbeat_secs: u64,
    /// Lower the compaction trigger for later turns when observed
    /// prefill latency is high for the context size sent.
    pub adaptive_context: bool,
    pub bash_timeout_ms: u64,
    pub approval_timeout_secs: u64,
}

impl Default for LlmToolsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            builtin: BUILTIN_TOOLS.iter().map(|s| s.to_string()).collect(),
            mcp_servers: Vec::new(),
            max_turns: 60,
            max_tool_calls: 300,
            execution_deadline_secs: 1800,
            per_turn_timeout_secs: 600,
            context_budget_chars: 200_000,
            context_budget_explicit: false,
            context_window_tokens: 64_000,
            effective_context_window_tokens: None,
            local_memory_budget_gb: None,
            kv_kb_per_token: None,
            compaction_trigger_percent: 80,
            compaction_enabled: true,
            max_retries: 2,
            output_reserve_tokens: 4096,
            tool_result_max_chars: 30_000,
            local_mode: false,
            prefill_watchdog_secs: 0,
            heartbeat_secs: 15,
            adaptive_context: true,
            bash_timeout_ms: 120_000,
            approval_timeout_secs: 3600,
        }
    }
}

impl LlmToolsConfig {
    /// Estimated chars (~4/token) at which structured compaction
    /// triggers: trigger% of the configured context window, capped
    /// by an explicitly-set legacy char budget when present.
    /// Input tokens usable after reserving output space (floored
    /// so a reserve larger than a small local window still leaves
    /// a workable budget instead of zero).
    /// Memory-aware effective window: explicit effective window
    /// wins; else a KV memory budget (budget GiB / KiB-per-token)
    /// derives it; else local mode defaults to
    /// [`LOCAL_EFFECTIVE_WINDOW_TOKENS`]. Always clamped to the
    /// configured/advertised window and floored at 4k so a bad
    /// budget cannot make the loop unusable. Hosted mode with no
    /// explicit values keeps the configured window unchanged.
    pub fn effective_window_tokens(&self) -> usize {
        let derived = match (self.local_memory_budget_gb, self.kv_kb_per_token) {
            (Some(gb), Some(kb)) if gb > 0 && kb > 0 => Some(gb.saturating_mul(1024 * 1024) / kb),
            _ => None,
        };
        let candidate = self
            .effective_context_window_tokens
            .or(derived)
            .or_else(|| self.local_mode.then_some(LOCAL_EFFECTIVE_WINDOW_TOKENS));
        match candidate {
            Some(effective) => effective
                .min(self.context_window_tokens)
                .max(4_000.min(self.context_window_tokens)),
            None => self.context_window_tokens,
        }
    }

    /// Human-readable warning when the effective (memory-aware)
    /// window is materially below the configured/advertised one,
    /// so a 53k/1M ring never again hides that prefill is already
    /// memory-throttled. `None` when they agree (within 10%).
    pub fn effective_window_warning(&self) -> Option<String> {
        let effective = self.effective_window_tokens();
        if effective.saturating_mul(10) >= self.context_window_tokens.saturating_mul(9) {
            return None;
        }
        let source = if self.effective_context_window_tokens.is_some() {
            "profile effective_context_window_tokens"
        } else if self.local_memory_budget_gb.is_some() && self.kv_kb_per_token.is_some() {
            "KV memory budget (local_memory_budget_gb / kv_kb_per_token)"
        } else {
            "local-mode default (raise effective_context_window_tokens              or set a KV memory budget if your machine holds more)"
        };
        Some(format!(
            "memory-aware effective context window is {effective} tokens,              not the configured/advertised {} tokens ({source});              compaction and the context ring use the effective window.              Coding continues via working-set digests, externalized              tool results (recall), and delegate/workflow offload              instead of holding everything in KV cache.",
            self.context_window_tokens
        ))
    }

    pub fn usable_input_tokens(&self) -> usize {
        self.effective_window_tokens()
            .saturating_sub(self.output_reserve_tokens)
            .max(1_000)
    }

    pub fn compaction_trigger_chars(&self) -> usize {
        // Budget allocation: reserve output tokens first, then the
        // trigger percent applies to the usable input window.
        let window_chars = self
            .usable_input_tokens()
            .saturating_mul(4)
            .saturating_mul(self.compaction_trigger_percent)
            / 100;
        if self.context_budget_explicit {
            window_chars.min(self.context_budget_chars)
        } else {
            window_chars
        }
    }

    /// Char cap for the transcript sent to the LLM summarizer:
    /// half the usable input window at ~4 chars/token (the other
    /// half leaves room for the summarizer prompt and its structured
    /// output), floored so tiny windows still get a usable excerpt
    /// and capped at the historical 100k so large windows behave
    /// exactly as before. A fixed 100k cap overflowed small-window
    /// local models, so their summarizer always fell back
    /// deterministically.
    pub fn summarizer_transcript_cap_chars(&self) -> usize {
        (self.usable_input_tokens().saturating_mul(2)).clamp(4_000, 100_000)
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
                | "execution_deadline_secs"
                | "per_turn_timeout_secs"
                | "context_budget_chars"
                | "context_window_tokens"
                | "effective_context_window_tokens"
                | "local_memory_budget_gb"
                | "kv_kb_per_token"
                | "compaction_trigger_percent"
                | "compaction_enabled"
                | "max_retries"
                | "output_reserve_tokens"
                | "tool_result_max_chars"
                | "local_mode"
                | "prefill_watchdog_secs"
                | "heartbeat_secs"
                | "adaptive_context"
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
    cfg.max_turns = bounded_usize(obj, "max_turns", cfg.max_turns, 1..=500)?;
    cfg.max_tool_calls = bounded_usize(obj, "max_tool_calls", cfg.max_tool_calls, 1..=2000)?;
    cfg.execution_deadline_secs = bounded_usize(
        obj,
        "execution_deadline_secs",
        cfg.execution_deadline_secs as usize,
        5..=86_400,
    )? as u64;
    cfg.per_turn_timeout_secs = bounded_usize(
        obj,
        "per_turn_timeout_secs",
        cfg.per_turn_timeout_secs as usize,
        1..=86_400,
    )? as u64;
    if let Some(enabled) = obj.get("compaction_enabled").filter(|v| !v.is_null()) {
        cfg.compaction_enabled = enabled
            .as_bool()
            .ok_or_else(|| "llm_tools.compaction_enabled must be a boolean".to_string())?;
    }
    cfg.context_window_tokens = bounded_usize(
        obj,
        "context_window_tokens",
        cfg.context_window_tokens,
        4_000..=2_000_000,
    )?;
    for (key, slot, range) in [
        (
            "effective_context_window_tokens",
            &mut cfg.effective_context_window_tokens,
            4_000..=2_000_000usize,
        ),
        (
            "local_memory_budget_gb",
            &mut cfg.local_memory_budget_gb,
            1..=1024usize,
        ),
        ("kv_kb_per_token", &mut cfg.kv_kb_per_token, 1..=65_536usize),
    ] {
        if obj.get(key).is_some_and(|v| !v.is_null()) {
            *slot = Some(bounded_usize(obj, key, 0, range)?);
        }
    }
    // Local mode may compact much earlier (memory-guarded KV
    // stalls well below the effective window); non-local keeps
    // the historical 50..=95 validation.
    let local_mode_early = obj
        .get("local_mode")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    cfg.compaction_trigger_percent = bounded_usize(
        obj,
        "compaction_trigger_percent",
        cfg.compaction_trigger_percent,
        if local_mode_early { 20..=95 } else { 50..=95 },
    )?;
    cfg.max_retries = bounded_usize(obj, "max_retries", cfg.max_retries, 0..=5)?;
    cfg.output_reserve_tokens = bounded_usize(
        obj,
        "output_reserve_tokens",
        cfg.output_reserve_tokens,
        256..=128_000,
    )?;
    cfg.context_budget_explicit = obj
        .get("context_budget_chars")
        .is_some_and(|v| !v.is_null());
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
    for (key, slot) in [
        ("local_mode", &mut cfg.local_mode),
        ("adaptive_context", &mut cfg.adaptive_context),
    ] {
        if let Some(v) = obj.get(key).filter(|v| !v.is_null()) {
            *slot = v
                .as_bool()
                .ok_or_else(|| format!("llm_tools.{key} must be a boolean"))?;
        }
    }
    cfg.prefill_watchdog_secs = bounded_usize(
        obj,
        "prefill_watchdog_secs",
        cfg.prefill_watchdog_secs as usize,
        0..=86_400,
    )? as u64;
    cfg.heartbeat_secs =
        bounded_usize(obj, "heartbeat_secs", cfg.heartbeat_secs as usize, 0..=600)? as u64;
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
    let mut cfg = parse_tools_config(profile.get("llm_tools_json"))?;
    // Local preset (oMLX memory guard etc.): robustness defaults
    // for any knob the profile did not set explicitly. A 64k
    // window is not a 64k *working* budget when KV prefill is
    // memory-throttled: compact earlier, chunk tool results,
    // watch for no-token stalls, adapt from observed prefill.
    let raw = profile.get("llm_tools_json");
    let obj = raw.and_then(|v| {
        if let Some(text) = v.as_str() {
            serde_json::from_str::<Value>(text).ok()
        } else {
            Some(v.clone())
        }
    });
    let absent = |key: &str| {
        obj.as_ref()
            .and_then(|v| v.as_object())
            .is_none_or(|o| o.get(key).is_none_or(|v| v.is_null()))
    };
    if cfg.local_mode || crate::llm::is_local_preset(profile["llm_preset"].as_str()) {
        cfg.local_mode = true;
        if absent("compaction_trigger_percent") {
            cfg.compaction_trigger_percent = 50;
        }
        if absent("tool_result_max_chars") {
            cfg.tool_result_max_chars = 12_000;
        }
        if absent("output_reserve_tokens") {
            cfg.output_reserve_tokens = 2_048;
        }
        if absent("prefill_watchdog_secs") {
            cfg.prefill_watchdog_secs = 240;
        }
        if absent("heartbeat_secs") {
            cfg.heartbeat_secs = 10;
        }
    }
    Ok(cfg)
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
             directories. Overwrites any existing file — prefer edit/patch for \
             existing files; use write for new files or full rewrites. Requires approval.",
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
        "patch" => (
            "Apply a unified diff inside the bound workspace (multi-file, multi-hunk; \
             git-style --- a/path / +++ b/path headers, /dev/null creates or deletes). \
             Context lines must match exactly or nothing is changed (atomic across \
             files). Prefer patch/edit over write for existing files. Requires approval.",
            json!({"type": "object", "properties": {
                "patch": {"type": "string", "description": "Unified diff text, e.g. --- a/src/x.rs\n+++ b/src/x.rs\n@@ -1,3 +1,3 @@\n context\n-old\n+new\n context"},
            }, "required": ["patch"]}),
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
        "recall" => (
            "Retrieve externalized tool-result / working-set content by lake              reference (ref from a [raxor externalized] stub) or search it by              query. Large results are stored in the token lake instead of              held in context; recall returns only the excerpt you ask for              (offset/limit lines), so coding does not need a huge KV cache.",
            json!({"type": "object", "properties": {
                "ref": {"type": "string", "description": "Lake reference id from an externalized stub"},
                "query": {"type": "string", "description": "Literal text to search externalized results for"},
                "offset": {"type": "integer", "description": "First line to return (1-based, default 1)"},
                "limit": {"type": "integer", "description": "Max lines to return (default 200, max 1000)"},
            }}),
            EffectClass::ReadOnly,
            "fs.read",
        ),
        "publish_artifact" => (
            "Publish a workspace file as a user-visible artifact card in the \
             chat (image/audio/video/pdf/text/zip or any file): snapshots the \
             file into the artifact lake with sniffed MIME type so the user \
             can preview/play/download it inline and from the Artifacts \
             panel. Use after generating media or a downloadable bundle \
             (TTS audio, picture, video, Playwright recording, zip). Path \
             is workspace-relative and must stay inside the workspace.",
            json!({"type": "object", "properties": {
                "path": {"type": "string", "description": "Workspace-relative file path"},
                "name": {"type": "string", "description": "Display filename (default: file name)"},
                "title": {"type": "string", "description": "Short card title/description"},
            }, "required": ["path"]}),
            EffectClass::ReadOnly,
            "artifact.publish",
        ),
        "delegate" => (
            "Offload a bounded sub-task and get back only its summary.              Bottleneck kinds (extraction/script/review/code/research)              delegate to an available free-quota ACP CLI (copilot/              opencode/antigravity, RSI UCB-ranked) when target=auto;              media/light kinds stay on the local LLM (less intensive).              ACP delegation passes the approval gate (mutating policy)              and is read-only inside (permission requests denied).              Local delegation is fresh-context, same tools, no recursion;              mutating/shell calls inside still pass the approval gate.",
            json!({"type": "object", "properties": {
                "task": {"type": "string", "description": "Self-contained sub-task with all needed context and the exact summary to return"},
                "task_kind": {"type": "string", "description": "extraction|script|review|code|research|planning|thesis|media|tts|general (default: classified from task)"},
                "target": {"type": "string", "enum": ["auto", "acp", "local"], "description": "auto (default): RSI policy routes bottleneck kinds to ACP if available, else local; media always local"},
                "provider": {"type": "string", "description": "Explicit ACP provider id (copilot|opencode|antigravity|registered); implies target=acp"},
                "max_turns": {"type": "integer", "description": "Local subagent turn cap (default 12, max 25)"},
            }, "required": ["task"]}),
            // Local delegation is orchestration only (effects via
            // gated sub-tools); ACP delegation is re-classified
            // mutating in gate_tool (external agent, quota spend).
            EffectClass::ReadOnly,
            "agent.delegate",
        ),
        _ => (
            "Run a shell command with `sh -c` in the bound workspace root, through the \
             sandboxed executor (backend/policy in the Workspace dialog; default backend \
             none = not OS-sandboxed, sandboxed backends confine writes to the workspace \
             + tmp and deny network by default). Environment is an allowlist \
             (PATH/HOME/LANG/TZ/USER/SHELL/TERM + RAXOR_WORKSPACE). Requires approval. \
             Long-running commands (dev servers, watchers) are auto-detected and run \
             detached in the background with log capture — or set background=true. \
             Never foreground a dev server.",
            json!({"type": "object", "properties": {
                "command": {"type": "string"},
                "timeout_ms": {"type": "integer", "description": "Capped by profile config"},
                "background": {"type": "boolean", "description": "Run detached (dev server/watcher); returns pid, log path, URL and log tail immediately"},
                "ready_url": {"type": "string", "description": "URL to probe for readiness in background mode"},
                "ready_timeout_ms": {"type": "integer", "description": "Readiness probe budget in background mode (default 8000, max 30000)"},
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
        // Sorted by name + canonical JSON key order at every
        // depth: byte-stable tool-definition prefix across
        // turns/runs (oMLX prefix/KV cache friendly), independent
        // of config/MCP discovery order or MCP schema key order.
        // LI 2026-12-28 oMLX logs: prefix cache reused only
        // 2,048/15,743 tokens, diverging at token 2,738 — early
        // prefix churn destroys reuse.
        let mut defs: Vec<&ToolDef> = self.defs.iter().collect();
        defs.sort_by(|a, b| a.name.cmp(&b.name));
        defs.iter()
            .map(|d| canonical_json_value(&d.provider_json()))
            .collect()
    }

    /// Fresh-context delegate toolset: same defs/root/sandbox/MCP
    /// clients, minus `delegate` itself (no recursion).
    pub fn clone_for_delegate(&self) -> PreparedTools {
        PreparedTools {
            defs: self
                .defs
                .iter()
                .filter(|d| d.name != "delegate")
                .cloned()
                .collect(),
            root: self.root.clone(),
            sandbox: self.sandbox.clone(),
            notes: self.notes.clone(),
            mcp_clients: self.mcp_clients.clone(),
        }
    }
    pub fn tool_names(&self) -> Vec<String> {
        // Sorted: the system note listing tools is part of the
        // prompt prefix; a stable order keeps local prefix/KV
        // cache reuse (oMLX boundary cache) across turns/runs.
        let mut names: Vec<String> = self.defs.iter().map(|d| d.name.clone()).collect();
        names.sort();
        names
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
            // recall/delegate need no workspace root (lake /
            // fresh-context subagent); file/shell builtins do.
            for name in cfg
                .builtin
                .iter()
                .filter(|n| matches!(n.as_str(), "recall" | "delegate"))
            {
                prepared.defs.push(builtin_def(name));
            }
            prepared
                .notes
                .push("builtin workspace tools not offered: no workspace/worktree bound".into());
        }
    }
    // Local mode: externalized-result stubs reference `recall`,
    // and coding within a memory limit needs `delegate` offload,
    // even when an older saved profile lists only the original
    // builtins. Auto-added and labelled, never silent.
    // publish_artifact auto-added when a workspace is bound, so
    // profiles saved before it existed can still surface media.
    if root.is_some() && cfg.enabled && prepared.def("publish_artifact").is_none() {
        prepared.defs.push(builtin_def("publish_artifact"));
        prepared
            .notes
            .push("publish_artifact tool auto-added (media/file artifact cards)".into());
    }
    if cfg.local_mode {
        for name in ["recall", "delegate"] {
            if prepared.def(name).is_none() {
                prepared.defs.push(builtin_def(name));
                prepared.notes.push(format!(
                    "{name} tool auto-added in local mode (memory-limit coding support)"
                ));
            }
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

fn tool_read(root: &Path, args: &Value, local_mode: bool) -> ToolOutcome {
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
    // Local mode outline-first: default read is capped smaller;
    // explicit limit still honoured up to the hard cap.
    let default_limit = if local_mode { 400 } else { 2000 };
    let limit = (args["limit"].as_u64().unwrap_or(default_limit) as usize).clamp(1, 5000);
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
        if local_mode {
            let outline = outline_lines(&lines, 40);
            if !outline.is_empty() {
                out.push_str(
                    "[outline of whole file — read the \
                               section you need by offset]\n",
                );
                out.push_str(&outline.join("\n"));
                out.push('\n');
            }
        }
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

// ---------- patch (unified diff) ----------

#[derive(Debug, Default)]
struct PatchHunk {
    old_start: usize,
    old_lines: Vec<String>,
    new_lines: Vec<String>,
    /// `\ No newline at end of file` seen after an old/new line.
    new_no_newline: bool,
}

#[derive(Debug, Default)]
struct PatchFile {
    old_path: Option<String>,
    new_path: Option<String>,
    hunks: Vec<PatchHunk>,
}

/// Strip a git `a/`/`b/` prefix, tab-separated timestamps, and
/// quotes from a `---`/`+++` header path. `/dev/null` => None.
fn patch_header_path(raw: &str) -> Option<String> {
    let raw = raw
        .split('\t')
        .next()
        .unwrap_or("")
        .trim()
        .trim_matches('"');
    if raw == "/dev/null" || raw.is_empty() {
        return None;
    }
    let stripped = raw
        .strip_prefix("a/")
        .or_else(|| raw.strip_prefix("b/"))
        .unwrap_or(raw);
    Some(stripped.to_string())
}

fn parse_hunk_header(line: &str) -> Result<(usize, usize, usize, usize), String> {
    // @@ -old_start[,old_count] +new_start[,new_count] @@ [context]
    let body = line
        .strip_prefix("@@")
        .and_then(|rest| rest.split("@@").next())
        .ok_or_else(|| format!("malformed hunk header {line:?}"))?;
    let mut old = None;
    let mut new = None;
    for part in body.split_whitespace() {
        let (sign, nums) = part.split_at(1);
        let (start, count) = match nums.split_once(',') {
            Some((a, b)) => (
                a.parse::<usize>()
                    .map_err(|_| format!("malformed hunk header {line:?}"))?,
                b.parse::<usize>()
                    .map_err(|_| format!("malformed hunk header {line:?}"))?,
            ),
            None => (
                nums.parse::<usize>()
                    .map_err(|_| format!("malformed hunk header {line:?}"))?,
                1,
            ),
        };
        match sign {
            "-" => old = Some((start, count)),
            "+" => new = Some((start, count)),
            _ => return Err(format!("malformed hunk header {line:?}")),
        }
    }
    let (old_start, old_count) = old.ok_or_else(|| format!("malformed hunk header {line:?}"))?;
    let (new_start, new_count) = new.ok_or_else(|| format!("malformed hunk header {line:?}"))?;
    Ok((old_start, old_count, new_start, new_count))
}

/// Parse a unified diff (git-style or plain `---`/`+++`). Header
/// lines between files (`diff --git`, `index`, mode lines) are
/// skipped; renames/binary patches are rejected explicitly.
fn parse_unified_diff(text: &str) -> Result<Vec<PatchFile>, String> {
    let mut lines: Vec<&str> = text.lines().collect();
    // Tolerate a markdown fence around the whole diff.
    if lines
        .first()
        .map(|l| l.trim_start().starts_with("```"))
        .unwrap_or(false)
    {
        lines.remove(0);
        if lines.last().map(|l| l.trim() == "```").unwrap_or(false) {
            lines.pop();
        }
    }
    let mut files: Vec<PatchFile> = Vec::new();
    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i].trim_end_matches('\r');
        i += 1;
        if line.trim().is_empty() {
            continue;
        }
        if line.starts_with("diff --git ")
            || line.starts_with("index ")
            || line.starts_with("new file mode")
            || line.starts_with("deleted file mode")
            || line.starts_with("old mode")
            || line.starts_with("new mode")
            || line.starts_with("similarity index")
            || line.starts_with("dissimilarity index")
        {
            continue;
        }
        if line.starts_with("rename from")
            || line.starts_with("rename to")
            || line.starts_with("copy from")
            || line.starts_with("copy to")
            || line.starts_with("Binary files")
            || line.starts_with("GIT binary patch")
        {
            return Err(format!(
                "patch: {line:?} is not supported (no renames/copies/binary); \
                 use write/edit for that change"
            ));
        }
        if let Some(rest) = line.strip_prefix("--- ") {
            let mut file = PatchFile {
                old_path: patch_header_path(rest),
                ..Default::default()
            };
            // Next non-empty line must be the +++ header.
            let mut plus = None;
            while i < lines.len() {
                let next = lines[i].trim_end_matches('\r');
                i += 1;
                if next.trim().is_empty() {
                    continue;
                }
                plus = next.strip_prefix("+++ ").map(str::to_string);
                if plus.is_none() {
                    return Err(format!(
                        "patch: expected '+++ <path>' after '---' header, got {next:?}"
                    ));
                }
                break;
            }
            let plus = plus.ok_or("patch: diff ends after '---' header")?;
            file.new_path = patch_header_path(&plus);
            if file.old_path.is_none() && file.new_path.is_none() {
                return Err("patch: both --- and +++ are /dev/null".into());
            }
            if let (Some(old), Some(new)) = (&file.old_path, &file.new_path) {
                if old != new {
                    return Err(format!(
                        "patch: rename {old:?} -> {new:?} is not supported; \
                         patch each path separately"
                    ));
                }
            }
            // Hunks for this file.
            while i < lines.len() {
                let next = lines[i].trim_end_matches('\r');
                if !next.starts_with("@@") {
                    break;
                }
                i += 1;
                let (old_start, old_count, _new_start, new_count) = parse_hunk_header(next)?;
                let mut hunk = PatchHunk {
                    old_start,
                    ..Default::default()
                };
                let (mut seen_old, mut seen_new) = (0usize, 0usize);
                let mut last_was_new = false;
                while seen_old < old_count || seen_new < new_count {
                    if i >= lines.len() {
                        return Err(format!(
                            "patch: hunk @@ -{old_start},{old_count} truncated \
                             (diff ended early)"
                        ));
                    }
                    let body = lines[i].trim_end_matches('\r');
                    i += 1;
                    if let Some(marker) = body.strip_prefix('\\') {
                        if marker.contains("No newline") {
                            if last_was_new {
                                hunk.new_no_newline = true;
                            }
                            continue;
                        }
                        return Err(format!("patch: unsupported diff line {body:?}"));
                    }
                    // An empty line is a context line whose leading
                    // space was stripped by the generator.
                    let (tag, content) = if body.is_empty() {
                        (' ', "")
                    } else {
                        (body.chars().next().unwrap(), &body[1..])
                    };
                    match tag {
                        ' ' => {
                            hunk.old_lines.push(content.to_string());
                            hunk.new_lines.push(content.to_string());
                            seen_old += 1;
                            seen_new += 1;
                            last_was_new = true;
                        }
                        '-' => {
                            hunk.old_lines.push(content.to_string());
                            seen_old += 1;
                            last_was_new = false;
                        }
                        '+' => {
                            hunk.new_lines.push(content.to_string());
                            seen_new += 1;
                            last_was_new = true;
                        }
                        _ => {
                            return Err(format!(
                                "patch: hunk line must start with ' ', '-', or '+': {body:?}"
                            ))
                        }
                    }
                }
                // A trailing `\ No newline` marker follows the hunk body.
                if i < lines.len() && lines[i].starts_with('\\') {
                    if lines[i].contains("No newline") && last_was_new {
                        hunk.new_no_newline = true;
                    }
                    i += 1;
                }
                if seen_old != old_count || seen_new != new_count {
                    return Err(format!(
                        "patch: hunk @@ -{old_start},{old_count} +{new_count} \
                         line counts do not match its body"
                    ));
                }
                file.hunks.push(hunk);
            }
            if file.hunks.is_empty() {
                return Err(format!(
                    "patch: no hunks for {:?}",
                    file.new_path
                        .as_deref()
                        .or(file.old_path.as_deref())
                        .unwrap_or("?")
                ));
            }
            files.push(file);
            continue;
        }
        return Err(format!(
            "patch: expected '--- <path>' file header, got {line:?} \
             (send a unified diff)"
        ));
    }
    if files.is_empty() {
        return Err(
            "patch: empty diff (send a unified diff with ---/+++ headers and @@ hunks)".into(),
        );
    }
    Ok(files)
}

/// Target paths named by a patch argument (for approval display /
/// grant lookup), without fully validating the diff.
fn patch_target_paths(args: &Value) -> Vec<String> {
    let Some(text) = args["patch"].as_str().or_else(|| args["diff"].as_str()) else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        if let Some(rest) = line.trim_end_matches('\r').strip_prefix("+++ ") {
            if let Some(path) = patch_header_path(rest) {
                if !out.contains(&path) {
                    out.push(path);
                }
            }
        }
    }
    out
}

/// Apply one file's hunks to its current text, verifying every
/// context/removed line exactly. The stated line number is tried
/// first (adjusted by earlier hunks); on mismatch a unique exact
/// occurrence of the old block elsewhere is accepted (line drift),
/// anything else fails and the caller changes nothing.
fn apply_patch_hunks(rel: &str, original: &str, file: &PatchFile) -> Result<String, String> {
    let ends_newline = original.ends_with('\n');
    let mut lines: Vec<String> = if original.is_empty() {
        Vec::new()
    } else {
        let mut parts: Vec<String> = original.split('\n').map(str::to_string).collect();
        if ends_newline {
            parts.pop();
        }
        parts
    };
    let mut ends_newline = ends_newline;
    let mut delta: i64 = 0;
    for (n, hunk) in file.hunks.iter().enumerate() {
        let stated = if hunk.old_lines.is_empty() {
            // Pure insertion: @@ -N,0 +.. inserts after line N.
            (hunk.old_start as i64 + delta).max(0) as usize
        } else {
            (hunk.old_start as i64 - 1 + delta).max(0) as usize
        };
        let matches_at = |at: usize, lines: &[String]| {
            at + hunk.old_lines.len() <= lines.len()
                && lines[at..at + hunk.old_lines.len()] == hunk.old_lines[..]
        };
        let at = if matches_at(stated, &lines) {
            stated
        } else if hunk.old_lines.is_empty() {
            return Err(format!(
                "patch: {rel} hunk {} insertion point line {} is past the end \
                 of the file ({} lines); re-read the file and regenerate the diff",
                n + 1,
                hunk.old_start,
                lines.len()
            ));
        } else {
            let hits: Vec<usize> = (0..=lines.len().saturating_sub(hunk.old_lines.len()))
                .filter(|&at| matches_at(at, &lines))
                .collect();
            match hits.as_slice() {
                [only] => *only,
                [] => {
                    let expected = hunk.old_lines.first().cloned().unwrap_or_default();
                    let found = lines.get(stated).cloned().unwrap_or_else(|| "<eof>".into());
                    return Err(format!(
                        "patch: context mismatch in {rel} hunk {} at line {}: \
                         expected {expected:?}, found {found:?}; nothing was changed — \
                         re-read the file and regenerate the diff",
                        n + 1,
                        hunk.old_start
                    ));
                }
                many => {
                    return Err(format!(
                        "patch: context for {rel} hunk {} matches {} places and not \
                         the stated line {}; add more context lines",
                        n + 1,
                        many.len(),
                        hunk.old_start
                    ));
                }
            }
        };
        let end = at + hunk.old_lines.len();
        lines.splice(at..end, hunk.new_lines.iter().cloned());
        if at + hunk.new_lines.len() == lines.len() {
            ends_newline = !hunk.new_no_newline;
        }
        delta += hunk.new_lines.len() as i64 - hunk.old_lines.len() as i64;
    }
    if lines.is_empty() {
        return Ok(String::new());
    }
    let mut out = lines.join("\n");
    if ends_newline {
        out.push('\n');
    }
    Ok(out)
}

struct PlannedPatch {
    path: PathBuf,
    rel: String,
    original: Option<String>,
    updated: Option<String>,
    hunks: usize,
}

/// `patch` builtin: unified-diff apply, multi-file/multi-hunk,
/// exact context verification, atomic across files (every file is
/// validated and computed in memory before any write; a write
/// failure rolls back files already replaced). fs.write approval
/// is enforced by the gate like edit/write.
fn tool_patch(root: &Path, args: &Value) -> ToolOutcome {
    let text = match args["patch"].as_str().or_else(|| args["diff"].as_str()) {
        Some(t) if !t.trim().is_empty() => t,
        _ => return ToolOutcome::err("patch must be a non-empty unified diff string".into()),
    };
    if text.len() > MAX_WRITE_BYTES {
        return ToolOutcome::err(format!(
            "patch is {} bytes; cap is {MAX_WRITE_BYTES}",
            text.len()
        ));
    }
    let files = match parse_unified_diff(text) {
        Ok(f) => f,
        Err(e) => return ToolOutcome::err(e),
    };
    // Plan phase: compute every file's new content; touch nothing.
    let mut planned: Vec<PlannedPatch> = Vec::new();
    for file in &files {
        let rel_arg = file
            .new_path
            .as_deref()
            .or(file.old_path.as_deref())
            .unwrap_or_default();
        let path = match resolve(root, rel_arg) {
            Ok(p) => p,
            Err(e) => return e,
        };
        if path.is_dir() {
            return ToolOutcome::err(format!("{rel_arg:?} is a directory"));
        }
        let rel = relative(root, &path);
        // A path may appear twice (create then modify): plan on
        // top of the earlier planned content.
        let prior = planned.iter().position(|p: &PlannedPatch| p.path == path);
        let current: Option<String> = match prior {
            Some(idx) => planned[idx].updated.clone(),
            None => {
                if path.exists() {
                    match read_text_capped(&path, 2 * MAX_READ_BYTES) {
                        Ok((text, truncated)) => {
                            if truncated {
                                return ToolOutcome::err(format!(
                                    "{rel} is larger than the {}-byte patch cap",
                                    2 * MAX_READ_BYTES
                                ));
                            }
                            Some(text)
                        }
                        Err(e) => return e,
                    }
                } else {
                    None
                }
            }
        };
        let creating = file.old_path.is_none();
        let deleting = file.new_path.is_none();
        if creating && current.is_some() {
            return ToolOutcome::err(format!(
                "patch: {rel} already exists but the diff creates it (--- /dev/null)"
            ));
        }
        if !creating && current.is_none() {
            return ToolOutcome::err(format!(
                "patch: {rel} does not exist (use --- /dev/null to create it)"
            ));
        }
        let updated_text = match apply_patch_hunks(&rel, current.as_deref().unwrap_or(""), file) {
            Ok(t) => t,
            Err(e) => return ToolOutcome::err(e),
        };
        if deleting && !updated_text.is_empty() {
            return ToolOutcome::err(format!(
                "patch: {rel} delete diff (+++ /dev/null) leaves content behind"
            ));
        }
        if updated_text.len() > MAX_WRITE_BYTES {
            return ToolOutcome::err(format!(
                "patched {rel} would be {} bytes; cap is {MAX_WRITE_BYTES}",
                updated_text.len()
            ));
        }
        let entry = PlannedPatch {
            path,
            rel,
            original: match prior {
                Some(idx) => planned[idx].original.clone(),
                None => current.clone(),
            },
            updated: if deleting { None } else { Some(updated_text) },
            hunks: file.hunks.len(),
        };
        match prior {
            Some(idx) => {
                let hunks = planned[idx].hunks + entry.hunks;
                planned[idx] = PlannedPatch { hunks, ..entry };
            }
            None => planned.push(entry),
        }
    }
    // Write phase: temp sibling + rename per file (permissions
    // preserved), deletes last; roll back on any failure.
    let mut done: Vec<usize> = Vec::new();
    let mut failure: Option<String> = None;
    for (idx, plan) in planned.iter().enumerate() {
        let result = (|| -> Result<(), String> {
            match &plan.updated {
                Some(content) => {
                    if let Some(parent) = plan.path.parent() {
                        std::fs::create_dir_all(parent)
                            .map_err(|e| format!("cannot create parent directories: {e}"))?;
                        // Re-resolve after creating parents (symlink
                        // components could redirect outside root).
                        match resolve(root, &plan.rel) {
                            Ok(recheck) if recheck == plan.path => {}
                            _ => {
                                return Err(format!(
                                    "path {:?} resolved differently after creating \
                                     parents; refusing",
                                    plan.rel
                                ))
                            }
                        }
                    }
                    let tmp = plan.path.with_file_name(format!(
                        ".raxor-patch-{}",
                        new_id().chars().take(8).collect::<String>()
                    ));
                    std::fs::write(&tmp, content)
                        .map_err(|e| format!("cannot write {:?}: {e}", plan.rel))?;
                    if let Ok(meta) = std::fs::metadata(&plan.path) {
                        let _ = std::fs::set_permissions(&tmp, meta.permissions());
                    }
                    if let Err(e) = std::fs::rename(&tmp, &plan.path) {
                        let _ = std::fs::remove_file(&tmp);
                        return Err(format!("cannot write {:?}: {e}", plan.rel));
                    }
                    Ok(())
                }
                None => std::fs::remove_file(&plan.path)
                    .map_err(|e| format!("cannot delete {:?}: {e}", plan.rel)),
            }
        })();
        match result {
            Ok(()) => done.push(idx),
            Err(e) => {
                failure = Some(e);
                break;
            }
        }
    }
    if let Some(e) = failure {
        // Best-effort rollback of files already replaced/deleted.
        for idx in done.iter().rev() {
            let plan = &planned[*idx];
            match &plan.original {
                Some(content) => {
                    let _ = std::fs::write(&plan.path, content);
                }
                None => {
                    let _ = std::fs::remove_file(&plan.path);
                }
            }
        }
        return ToolOutcome::err(format!("{e} (patch rolled back)"));
    }
    let summary: Vec<String> = planned
        .iter()
        .map(|plan| {
            let verb = match (&plan.original, &plan.updated) {
                (None, Some(_)) => "created",
                (Some(_), None) => "deleted",
                _ => "patched",
            };
            format!(
                "{verb} {} ({} hunk{})",
                plan.rel,
                plan.hunks,
                if plan.hunks == 1 { "" } else { "s" }
            )
        })
        .collect();
    ToolOutcome::ok(summary.join(", "))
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

fn tool_grep(root: &Path, args: &Value, cancel: &AtomicBool, local_mode: bool) -> ToolOutcome {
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
    // Local mode: grep floods are prefill poison — smaller
    // default and hard cap; narrow pattern/path/glob instead.
    let (default_max, hard_max) = if local_mode { (30, 100) } else { (100, 500) };
    let max_results =
        (args["max_results"].as_u64().unwrap_or(default_max) as usize).clamp(1, hard_max);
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

// ---------- background / long-running bash (LI 2026-12-27) ----------
// A dev server (`npm run dev --host 0.0.0.0 2>&1 &`) used to hang
// the conversation: the shell exited but the grandchild held the
// stdout pipe open, so reading output never reached EOF. Long-
// running commands now run detached with log capture and a
// readiness probe, returning immediately with pid/url/log tail.

#[derive(Debug, Clone)]
pub struct BackgroundProcess {
    pub pid: u32,
    pub command: String,
    pub log_path: String,
    pub url: Option<String>,
}

fn background_registry() -> &'static std::sync::Mutex<HashMap<u32, BackgroundProcess>> {
    static REGISTRY: std::sync::OnceLock<std::sync::Mutex<HashMap<u32, BackgroundProcess>>> =
        std::sync::OnceLock::new();
    REGISTRY.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

pub fn list_background_processes() -> Vec<BackgroundProcess> {
    let mut out: Vec<_> = background_registry()
        .lock()
        .unwrap()
        .values()
        .cloned()
        .collect();
    out.sort_by_key(|p| p.pid);
    out
}

/// Kill a detached process group started by the bash tool.
/// Only pids in the registry are killable (never arbitrary pids).
pub fn kill_background_process(pid: u32) -> bool {
    let known = background_registry().lock().unwrap().remove(&pid);
    if known.is_none() {
        return false;
    }
    #[cfg(unix)]
    unsafe {
        libc::killpg(pid as libc::pid_t, libc::SIGTERM);
    }
    true
}

/// True when the command backgrounds itself (`... &`, `nohup ...`)
/// or matches a known long-running server/watcher shape.
pub fn is_long_running_command(command: &str) -> bool {
    let cmd = command.trim();
    let lower = cmd.to_ascii_lowercase();
    // Trailing background operator (not `&&`).
    let trimmed = lower.trim_end_matches([';', ' ']);
    if trimmed.ends_with('&') && !trimmed.ends_with("&&") {
        return true;
    }
    if lower.starts_with("nohup ") || lower.contains(" nohup ") {
        return true;
    }
    const PATTERNS: &[&str] = &[
        "npm run dev",
        "npm run start",
        "npm run serve",
        "npm start",
        "pnpm dev",
        "pnpm run dev",
        "pnpm start",
        "pnpm run start",
        "yarn dev",
        "yarn start",
        "bun dev",
        "bun run dev",
        "vite",
        "next dev",
        "next start",
        "nuxt dev",
        "astro dev",
        "webpack serve",
        "webpack-dev-server",
        "nodemon",
        "python -m http.server",
        "python3 -m http.server",
        "uvicorn",
        "flask run",
        "rails server",
        "rails s ",
        "cargo run",
        "cargo watch",
        "go run .",
        "php -S",
        "deno task dev",
        "turbo dev",
        "nx serve",
        "ng serve",
        "vue-cli-service serve",
        "react-scripts start",
        "tail -f",
        "watch ",
    ];
    PATTERNS.iter().any(|pat| {
        lower == *pat
            || lower.starts_with(&format!("{pat} "))
            || lower.contains(&format!(" {pat} "))
            || lower.contains(&format!(" {pat}\n"))
            || lower.contains(&format!("&& {pat}"))
            || lower.contains(&format!("; {pat}"))
            || lower.ends_with(&format!(" {pat}"))
    })
}

/// First http(s) URL in log text, or a localhost:port mention.
fn detect_ready_url(log: &str) -> Option<String> {
    for token in log.split(|c: char| c.is_whitespace() || c == '"' || c == '\'') {
        let t = token.trim_end_matches(['.', ',', ')', ']']);
        if (t.starts_with("http://") || t.starts_with("https://")) && t.len() > 10 {
            return Some(t.to_string());
        }
    }
    // "listening on port 5173" / "port: 8080" shapes.
    let lower = log.to_ascii_lowercase();
    for marker in ["localhost:", "127.0.0.1:", "0.0.0.0:", "port ", "port:"] {
        if let Some(idx) = lower.rfind(marker) {
            let digits: String = lower[idx + marker.len()..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if let Ok(port) = digits.parse::<u16>() {
                if port > 0 {
                    return Some(format!("http://127.0.0.1:{port}/"));
                }
            }
        }
    }
    None
}

fn url_port(url: &str) -> Option<u16> {
    let rest = url.split("://").nth(1)?;
    let authority = rest.split('/').next()?;
    if let Some((_, port)) = authority.rsplit_once(':') {
        return port.parse().ok();
    }
    if url.starts_with("https://") {
        Some(443)
    } else {
        Some(80)
    }
}

async fn probe_ready(url: &str) -> bool {
    let Some(port) = url_port(url) else {
        return false;
    };
    let addr = format!("127.0.0.1:{port}");
    matches!(
        tokio::time::timeout(
            Duration::from_millis(400),
            tokio::net::TcpStream::connect(&addr),
        )
        .await,
        Ok(Ok(_))
    )
}

fn log_tail(path: &Path, max_chars: usize) -> String {
    let Ok(bytes) = std::fs::read(path) else {
        return String::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let start = text.len().saturating_sub(max_chars);
    text[start..].to_string()
}

async fn tool_bash_background(
    root: &Path,
    command: &str,
    args: &Value,
    mut prepared: crate::sandbox::PreparedCommand,
) -> ToolOutcome {
    let log_dir = root.join(".raxor").join("logs");
    if let Err(e) = std::fs::create_dir_all(&log_dir) {
        return ToolOutcome::err(format!("cannot create log dir: {e}"));
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let log_path = log_dir.join(format!("bash-{stamp}.log"));
    let log_file = match std::fs::File::create(&log_path) {
        Ok(f) => f,
        Err(e) => return ToolOutcome::err(format!("cannot create log file: {e}")),
    };
    let log_err = match log_file.try_clone() {
        Ok(f) => f,
        Err(e) => return ToolOutcome::err(format!("cannot clone log file: {e}")),
    };
    prepared
        .command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(log_file))
        .stderr(std::process::Stdio::from(log_err))
        .kill_on_drop(false);
    #[cfg(unix)]
    prepared.command.process_group(0);
    let mut child = match prepared.command.spawn() {
        Ok(c) => c,
        Err(e) => return ToolOutcome::err(format!("failed to spawn sh: {e}")),
    };
    let pid = child.id().unwrap_or(0);
    // Keep the sandbox tmp dir alive in the registry entry's log
    // dir instead: prepared drops here (tmp removed), the process
    // group keeps running detached.
    drop(prepared);
    let ready_timeout_ms = args["ready_timeout_ms"]
        .as_u64()
        .unwrap_or(8_000)
        .clamp(500, 30_000);
    let explicit_url = args["ready_url"].as_str().map(str::to_string);
    let deadline = Instant::now() + Duration::from_millis(ready_timeout_ms);
    let mut url: Option<String> = explicit_url.clone();
    let mut ready = false;
    let mut exited: Option<std::process::ExitStatus> = None;
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            exited = Some(status);
            break;
        }
        let tail = log_tail(&log_path, 8_000);
        if url.is_none() {
            url = detect_ready_url(&tail);
        }
        if let Some(u) = &url {
            if probe_ready(u).await {
                ready = true;
                break;
            }
        }
        if Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let tail = log_tail(&log_path, 4_000);
    let rel_log = log_path
        .strip_prefix(root)
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| log_path.to_string_lossy().to_string());
    if let Some(status) = exited {
        let code = status.code();
        let content = format!(
            "[background process exited] pid={pid} exit={} log={rel_log}\n[log tail]\n{tail}",
            code.map(|c| c.to_string())
                .unwrap_or_else(|| "signal".into())
        );
        return if code == Some(0) {
            ToolOutcome::ok(content)
        } else {
            ToolOutcome::err(content)
        };
    }
    background_registry().lock().unwrap().insert(
        pid,
        BackgroundProcess {
            pid,
            command: command.to_string(),
            log_path: rel_log.clone(),
            url: url.clone(),
        },
    );
    // Reap in background so the registry does not leak zombies.
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    ToolOutcome::ok(format!(
        "[background process] pid={pid} running log={rel_log}{} ready={}\n\
         Started detached; it does not block this conversation. \
         Stop it with the Stop button on this step or `kill -- -{pid}`. \
         Check output with `tail -n 100 {rel_log}`.\n[log tail]\n{tail}",
        url.as_ref()
            .map(|u| format!(" url={u}"))
            .unwrap_or_default(),
        if ready {
            "yes"
        } else {
            "not yet (still starting or no URL detected)"
        },
    ))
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
    // Long-running/background: explicit flag or detected dev-server
    // shape. Detached with log capture; never blocks the turn.
    let background =
        args["background"].as_bool().unwrap_or(false) || is_long_running_command(&command);
    // RSI R4: spawn through the sandboxed executor (fail-closed
    // when policy requires a sandbox that is unavailable).
    let mut prepared = match crate::sandbox::SandboxExecutor::new(policy.clone()).prepare(
        &crate::sandbox::ExecutionRequest {
            kind: crate::sandbox::ExecutionKind::Bash,
            program: "sh".into(),
            args: vec!["-c".into(), command.clone()],
            cwd: root.to_path_buf(),
            env: vec![("RAXOR_WORKSPACE".into(), root.to_string_lossy().to_string())],
            fs: crate::sandbox::FsAccess {
                read_write: vec![root.to_path_buf()],
                read_only: vec![],
            },
            // Dev servers listen on a port: declare network so a
            // sandboxed backend can allow it (approval already ran).
            network_declared: background,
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
    if background {
        return tool_bash_background(root, &command, args, prepared).await;
    }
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
    // A backgrounded grandchild can hold the pipes open after the
    // shell exits; bound the reader wait and detach instead of
    // hanging the conversation (LI 2026-12-27).
    let mut out_task = out_task;
    let mut err_task = err_task;
    let (out_bytes, out_trunc) =
        match tokio::time::timeout(Duration::from_millis(750), &mut out_task).await {
            Ok(joined) => joined.unwrap_or_default(),
            Err(_) => {
                out_task.abort();
                (Vec::new(), true)
            }
        };
    let (err_bytes, err_trunc) =
        match tokio::time::timeout(Duration::from_millis(250), &mut err_task).await {
            Ok(joined) => joined.unwrap_or_default(),
            Err(_) => {
                err_task.abort();
                (Vec::new(), true)
            }
        };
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
    /// Owner for token-lake externalization/recall; `None`
    /// resolves from the conversation row when needed.
    pub owner_id: Option<String>,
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
            "patch" => patch_target_paths(args).join(", "),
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
        ToolKind::Builtin(name) => {
            let root = root?;
            // patch names its files in the diff headers, not `path`.
            let path = if name == "patch" {
                patch_target_paths(args).into_iter().next()?
            } else {
                args["path"].as_str()?.to_string()
            };
            // On containment failure still return the lexical target
            // (root-joined, `..` unresolved): grant lookup then
            // correctly fails path_within(grant_root, target) instead
            // of treating an escape attempt as a path-less call a
            // capability-wide grant would auto-allow. Execution
            // itself re-checks containment and refuses.
            Some(
                raxor_core::resolve_within(root, &path)
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_else(|_| {
                        let cand = Path::new(&path);
                        if cand.is_absolute() {
                            path.clone()
                        } else {
                            root.join(cand).to_string_lossy().to_string()
                        }
                    }),
            )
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
    // Delegate policy: local delegation is read-only orchestration;
    // ACP delegation spends external quota and runs an external
    // agent, so it follows the mutating rule (approval by
    // default) unless rules.delegate explicitly sets
    // allow|approval|deny. Media kinds never go to ACP.
    let delegate_acp = def.name == "delegate" && {
        let kind = args["task_kind"]
            .as_str()
            .map(raxor_workflow::rsi::normalize_task_kind)
            .unwrap_or_else(|| {
                raxor_workflow::rsi::classify_task_kind(args["task"].as_str().unwrap_or(""))
                    .to_string()
            });
        !raxor_workflow::rsi::LOCAL_ONLY_KINDS.contains(&kind.as_str())
            && (args["provider"].as_str().is_some()
                || args["target"].as_str() == Some("acp")
                || (args["target"].as_str() != Some("local")
                    && raxor_workflow::rsi::ACP_BOTTLENECK_KINDS.contains(&kind.as_str())))
    };
    let default_rule = if delegate_acp {
        "approval"
    } else {
        match def.effect {
            EffectClass::ReadOnly => "allow",
            _ => "approval",
        }
    };
    let rule = if def.name == "delegate" {
        gate.rules["delegate"]
            .as_str()
            .or_else(|| {
                if delegate_acp {
                    gate.rules["mutating"].as_str()
                } else {
                    gate.rules[def.effect.rule_key()].as_str()
                }
            })
            .unwrap_or(default_rule)
    } else {
        gate.rules[def.effect.rule_key()]
            .as_str()
            .unwrap_or(default_rule)
    };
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
    let command = match &def.kind {
        ToolKind::Builtin(name) if name == "bash" => args["command"]
            .as_str()
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(str::to_string),
        _ => None,
    };
    if let Some(_grant) = crate::bridge::find_grant_scoped(
        st,
        "",
        Some(&gate.conversation_id),
        gate.workspace_id.as_deref(),
        &def.capability,
        target_path.as_deref(),
        command.as_deref(),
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
    let grant_root = root.map(|r| r.to_string_lossy().to_string());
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
        "command": command,
        // Always-Allow scopes the user can pick (exact file /
        // directory /* / workspace * / capability-wide; shell:
        // exact command / prefix pattern / any-in-workspace /
        // any). Defaults: read=workspace, write=directory,
        // shell=command-prefix.
        // grantScope stays as the legacy summary label.
        "grantScope": crate::bridge::grant_scope_label(&def.capability),
        "grantRoot": grant_root,
        "defaultGrantScope": crate::bridge::default_grant_scope(
            &def.capability,
            target_path.as_deref(),
            command.as_deref(),
            grant_root.as_deref(),
        ),
        "scopeOptions": crate::bridge::grant_scope_options(
            &def.capability,
            target_path.as_deref(),
            grant_root.as_deref(),
            command.as_deref(),
        ),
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

/// Synthetic user turn inserted when a provider-bound history has
/// no usable user query. Some local chat templates (oMLX serving
/// Qwen-style models) reject such requests outright with HTTP 400
/// "Chat template rendering failed: No user query found in
/// messages" — exactly what compaction produces when it summarizes
/// the sole user turn into a system summary and retains only an
/// assistant/tool tail, and what a tool-only resumed history looks
/// like. Labelled synthetic so it is never mistaken for a real
/// user instruction; the original request survives in the
/// compaction summary / system context it points at.
pub const SYNTHETIC_CONTINUE_USER_MESSAGE: &str = "[raxor] Continue the task from the \
    context in this conversation (system instructions, compaction summary, and tool \
    history). The original user request is recorded there; do not ask the user to \
    repeat it. (Synthetic continue turn inserted by RAXOR because the retained \
    history contained no user message.)";

/// A user message a chat template can use as the query: non-empty
/// text content, either a plain string or content parts carrying
/// text. An empty/whitespace/null user message does not count —
/// templates searching for the (last) user query find nothing.
fn user_message_has_query(message: &Value) -> bool {
    if message["role"] != "user" {
        return false;
    }
    match &message["content"] {
        Value::String(text) => !text.trim().is_empty(),
        Value::Array(parts) => parts.iter().any(|part| {
            part.as_str().is_some_and(|t| !t.trim().is_empty())
                || part["text"].as_str().is_some_and(|t| !t.trim().is_empty())
        }),
        _ => false,
    }
}

/// Guarantee provider-bound `messages` contain a usable user
/// query, inserting [`SYNTHETIC_CONTINUE_USER_MESSAGE`] when they
/// do not. Returns true when it changed the history. Idempotent:
/// a history that already carries a user query (the normal case,
/// including a tool loop whose tail is assistant/tool only) is
/// left untouched, so this is safe to call before every provider
/// attempt — initial assembly, after compaction, and on every
/// retry path that may have compacted the user turn away.
///
/// Placement: after the leading system prefix (which includes a
/// compaction summary message) and before the retained
/// assistant/tool tail, so the sequence stays in the canonical
/// system -> user -> assistant/tool shape strict chat templates
/// expect, and tool-call/tool-result pairing is never split. An
/// existing but empty last user message is filled in place
/// instead (templates that pick the last user query would
/// otherwise still find an empty one).
pub fn ensure_user_query(messages: &mut Vec<Value>) -> bool {
    if let Some(last_user) = messages.iter().rposition(|m| m["role"] == "user") {
        if user_message_has_query(&messages[last_user]) {
            return false;
        }
        // Last user turn is empty: fill it rather than adding a
        // second user message the template might not pick.
        messages[last_user]["content"] = json!(SYNTHETIC_CONTINUE_USER_MESSAGE);
        return true;
    }
    let insert_at = messages
        .iter()
        .take_while(|m| m["role"] == "system")
        .count();
    messages.insert(
        insert_at,
        json!({"role": "user", "content": SYNTHETIC_CONTINUE_USER_MESSAGE}),
    );
    true
}

/// Deterministic compaction (no LLM summary): when the estimated
/// context exceeds `budget_chars`, older tool results are replaced
/// by a labelled head excerpt, older prose is truncated with a
/// label, and — only if still over — oldest message groups
/// (assistant tool_calls + their tool results together, so pairing
/// never breaks) are dropped behind one labelled summary message.
/// System messages and the last 6 messages are never touched.
/// Dropping can remove the sole user turn (retained tail is
/// assistant/tool only), so a synthetic continue user turn is
/// restored before returning — see [`ensure_user_query`].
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
    ensure_user_query(messages);
    Some(format!(
        "context compacted to fit {budget_chars} chars: {compacted_results} tool \
         result(s) summarized, {truncated} message(s) truncated, {dropped} dropped"
    ))
}

// ---------- structured context compaction (OpenCode format) ----------

pub const COMPACTION_HEADINGS: [&str; 10] = [
    "Objective",
    "Requirements",
    "Decisions",
    "Work State",
    "Completed",
    "Active",
    "Blocked",
    "Next Move",
    "Relevant Files",
    "Important Context",
];

pub fn estimate_context_chars(messages: &[Value]) -> usize {
    messages.iter().map(message_chars).sum()
}

/// Serialized size of the tool definitions sent with every
/// provider request. They occupy context exactly like messages,
/// so a messages-only estimate under-counts by this much on
/// every turn (material with many MCP tools / a small window).
pub fn estimate_tool_schema_chars(tools: &[Value]) -> usize {
    tools.iter().map(|t| t.to_string().len()).sum()
}

/// Estimated request size: messages plus tool schemas.
pub fn estimate_request_chars(messages: &[Value], tools: Option<&[Value]>) -> usize {
    estimate_context_chars(messages) + tools.map(estimate_tool_schema_chars).unwrap_or(0)
}

/// Provider rejected the request because the prompt exceeds the
/// model's real context window. Matched on the provider error
/// text (which now preserves `error.code`/`error.type`, see
/// `llm::provider_error_message`): OpenAI-compatible servers use
/// `context_length_exceeded`, local servers (oMLX/MLX-LM/Ollama/
/// LM Studio) variously say prompt-too-long / maximum context /
/// too many tokens. This is the one provider failure compaction
/// can fix, so it gets a compact-and-retry instead of killing
/// the run; auth/rate-limit/transport errors never match.
pub fn context_overflow_provider_error(message: &str) -> bool {
    let m = message.to_lowercase();
    [
        "context_length_exceeded",
        "context length exceeded",
        "maximum context length",
        "max context length",
        "exceeds the context",
        "context window",
        "prompt is too long",
        "prompt too long",
        "input is too long",
        "input too long",
        "too many tokens",
        "request too large for model",
    ]
    .iter()
    .any(|needle| m.contains(needle))
}

/// Project this turn's provider input tokens from the last turn's
/// reported `input_tokens` (ground truth: includes tool schemas
/// and the provider's real tokenizer) adjusted by the estimated
/// char delta of the messages since that request (~4 chars/token,
/// signed so a compaction shrink counts too).
pub fn projected_input_tokens(
    last_input_tokens: u64,
    last_request_message_chars: usize,
    current_message_chars: usize,
) -> u64 {
    let delta_chars = current_message_chars as i128 - last_request_message_chars as i128;
    (last_input_tokens as i128 + delta_chars / 4).max(0) as u64
}

/// The one live context-token number: provider-reported
/// `input_tokens` projected by the message-char delta since that
/// request (tool results / new turns included in the delta), or —
/// before any provider report — messages + tool schemas at
/// ~4 chars/token. The compaction trigger, the prefill heartbeat
/// and the UI context ring all use this same value, so the ring
/// can never show a thread-text-only estimate far below what is
/// actually being prefilled (LI 2026-12-28: ring 4,641 while
/// ~9,435 tokens prefilled at turn 27). Returns (tokens, source).
pub fn live_context_tokens(
    last_input_tokens: Option<u64>,
    last_request_message_chars: usize,
    request_message_chars: usize,
    overhead_chars: usize,
) -> (u64, &'static str) {
    match last_input_tokens {
        Some(last) => (
            projected_input_tokens(last, last_request_message_chars, request_message_chars),
            "provider_projected",
        ),
        None => (
            ((request_message_chars + overhead_chars) / 4) as u64,
            "estimate_incl_schemas",
        ),
    }
}

/// A usable structured summary carries every heading (markdown
/// hashes/bold tolerated) and some body text.
pub fn structured_summary_valid(text: &str) -> bool {
    if text.trim().len() < 80 {
        return false;
    }
    let lower = text.to_lowercase();
    COMPACTION_HEADINGS
        .iter()
        .all(|h| lower.contains(&h.to_lowercase()))
}

fn excerpt(text: &str, cap: usize) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= cap {
        flat
    } else {
        format!("{}…", flat.chars().take(cap).collect::<String>())
    }
}

/// Deterministic structured summary (fallback when the LLM
/// summarizer fails or returns an invalid shape): facts extracted
/// mechanically from the messages being compacted — first user
/// objective, user requirements, tool calls completed, error
/// results as blocked, file paths from tool arguments. Labelled
/// deterministic; never presented as an LLM summary.
pub fn deterministic_structured_summary(head: &[Value]) -> String {
    let users: Vec<String> = head
        .iter()
        .filter(|m| m["role"] == "user")
        .filter_map(|m| m["content"].as_str().map(|t| excerpt(t, 300)))
        .filter(|t| !t.is_empty())
        .collect();
    let mut completed: Vec<String> = Vec::new();
    let mut blocked: Vec<String> = Vec::new();
    let mut files: Vec<String> = Vec::new();
    // Code state preserved across compaction: modified files,
    // test/build commands, externalized-result refs. Without
    // this a compacted coding run re-studies the same library.
    let mut modified_files: Vec<String> = Vec::new();
    let mut test_commands: Vec<String> = Vec::new();
    let mut external_refs: Vec<String> = Vec::new();
    for m in head {
        if let Some(calls) = m["tool_calls"].as_array() {
            for call in calls {
                let name = call["function"]["name"].as_str().unwrap_or("tool");
                let args = call["function"]["arguments"].as_str().unwrap_or("{}");
                completed.push(format!("{name}({})", excerpt(args, 120)));
                if let Ok(v) = serde_json::from_str::<Value>(args) {
                    for key in ["path", "file", "cwd"] {
                        if let Some(p) = v[key].as_str() {
                            if !files.iter().any(|f| f == p) {
                                files.push(p.to_string());
                            }
                            if matches!(name, "write" | "edit" | "patch")
                                && !modified_files.iter().any(|f| f == p)
                            {
                                modified_files.push(p.to_string());
                            }
                        }
                    }
                    if name == "patch" {
                        for path in patch_target_paths(&v) {
                            if !modified_files.iter().any(|f| f == &path) {
                                modified_files.push(path);
                            }
                        }
                    }
                    if name == "bash" {
                        if let Some(command) = v["command"].as_str() {
                            let lower = command.to_lowercase();
                            if [
                                "cargo test",
                                "cargo build",
                                "cargo clippy",
                                "npm test",
                                "pnpm test",
                                "vitest",
                                "playwright",
                                "pytest",
                                "go test",
                                "make test",
                            ]
                            .iter()
                            .any(|needle| lower.contains(needle))
                            {
                                test_commands.push(excerpt(command, 160));
                            }
                        }
                    }
                }
            }
        }
        if m["role"] == "tool" {
            if let Some(content) = m["content"].as_str() {
                if content.contains("[raxor externalized]") {
                    let tokens: Vec<&str> = content.split_whitespace().collect();
                    for pair in tokens.windows(2) {
                        if pair[0] == "ref" {
                            let reference = pair[1]
                                .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-')
                                .to_string();
                            if reference.len() >= 8 && !external_refs.contains(&reference) {
                                external_refs.push(reference);
                            }
                        }
                    }
                }
                let lower = content.to_lowercase();
                if lower.contains("error")
                    || lower.contains("denied")
                    || lower.contains("failed")
                    || lower.contains("timed out")
                {
                    blocked.push(format!(
                        "{}: {}",
                        m["name"].as_str().unwrap_or("tool"),
                        excerpt(content, 160)
                    ));
                }
            }
        }
    }
    let last_assistant = head
        .iter()
        .rev()
        .find(|m| m["role"] == "assistant")
        .and_then(|m| m["content"].as_str())
        .map(|t| excerpt(t, 300))
        .filter(|t| !t.is_empty());
    let bullet = |items: &[String], empty: &str| -> String {
        if items.is_empty() {
            format!("- {empty}")
        } else {
            items
                .iter()
                .take(20)
                .map(|i| format!("- {i}"))
                .collect::<Vec<_>>()
                .join("\n")
        }
    };
    format!(
        "Objective\n- {}\nRequirements\n{}\nDecisions\n- (none recorded deterministically)\n\
         Work State\nCompleted\n{}\nActive\n- {}\nBlocked\n{}\n\
         Next Move\n1. Continue the task from the retained recent messages; re-read files with tools when exact contents matter.\n\
         Relevant Files\n{}\nImportant Context\n- Code state: modified files: {}; test/build commands run: {}; externalized result refs (recall by ref): {}.\n- Deterministic compaction fallback: {} older message(s) summarized mechanically (no LLM summary); exact tool outputs were not retained.",
        users.first().cloned().unwrap_or_else(|| "(not recorded)".into()),
        bullet(&users, "(none recorded)"),
        bullet(&completed, "(no tool calls recorded)"),
        last_assistant.unwrap_or_else(|| "(in progress)".into()),
        bullet(&blocked, "(none)"),
        bullet(&files, "(none recorded)"),
        if modified_files.is_empty() {
            "(none)".into()
        } else {
            modified_files.join(", ")
        },
        if test_commands.is_empty() {
            "(none)".into()
        } else {
            test_commands.join("; ")
        },
        if external_refs.is_empty() {
            "(none)".into()
        } else {
            external_refs.join(", ")
        },
        head.len(),
    )
}

fn render_transcript(head: &[Value], cap_chars: usize) -> String {
    let mut out = String::new();
    for m in head {
        let role = m["role"].as_str().unwrap_or("?");
        if let Some(content) = m["content"].as_str() {
            if !content.trim().is_empty() {
                out.push_str(&format!("[{role}] {}\n", excerpt(content, 2000)));
            }
        }
        if let Some(calls) = m["tool_calls"].as_array() {
            for call in calls {
                out.push_str(&format!(
                    "[tool_call {}] {}\n",
                    call["function"]["name"].as_str().unwrap_or("tool"),
                    excerpt(call["function"]["arguments"].as_str().unwrap_or(""), 300)
                ));
            }
        }
        if out.len() > cap_chars {
            let label = "[transcript truncated for summarizer]\n";
            let mut cut = cap_chars.saturating_sub(label.len());
            while cut > 0 && !out.is_char_boundary(cut) {
                cut -= 1;
            }
            out.truncate(cut);
            out.push_str(label);
            break;
        }
    }
    out
}

/// Provider messages for the summarizer call. The transcript —
/// which may itself be tool-only, with no user turn — is embedded
/// in an explicit user prompt, and [`ensure_user_query`] guards
/// the result, so the summarizer request always carries a user
/// query even when the history being summarized does not (oMLX
/// chat templates reject user-less requests with HTTP 400).
fn summarizer_messages(tools_cfg: &LlmToolsConfig, head: &[Value]) -> Vec<Value> {
    let prompt = format!(
        "Summarize the conversation transcript below for context compaction. \
         Use EXACTLY these headings, in this order, each on its own line: \
         Objective / Requirements / Decisions / Work State / Completed / \
         Active / Blocked / Next Move / Relevant Files / Important Context. \
         Completed/Active/Blocked are subsections under Work State. \
         Preserve concrete facts: file paths, commands, decisions, errors, \
         exact identifiers, and what remains to do. Preserve code state \
         explicitly: modified files, test/build commands and outcomes, \
         externalized result refs (recall), and working-set outlines. \
         Use '- (none)' for empty \
         sections. Do not invent facts not in the transcript.\n\nTranscript:\n{}",
        render_transcript(head, tools_cfg.summarizer_transcript_cap_chars())
    );
    let mut messages = vec![
        json!({"role": "system", "content": "You produce structured context-compaction summaries."}),
        json!({"role": "user", "content": prompt}),
    ];
    ensure_user_query(&mut messages);
    messages
}

async fn summarize_with_llm(
    cfg: &LlmConfig,
    tools_cfg: &LlmToolsConfig,
    head: &[Value],
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<(String, Option<LlmUsage>), String> {
    let messages = summarizer_messages(tools_cfg, head);
    let (mut rx, handle) = crate::llm::stream_chat(cfg, messages)?;
    let deadline = Instant::now() + timeout;
    let mut text = String::new();
    let mut usage: Option<LlmUsage> = None;
    loop {
        tokio::select! {
            event = rx.recv() => match event {
                Some(LlmStreamEvent::Connected) => {}
                Some(LlmStreamEvent::Delta(d)) => text.push_str(&d),
                Some(LlmStreamEvent::Reasoning(_)) => {}
                Some(LlmStreamEvent::Done { usage: u, .. }) => {
                    usage = u;
                    break;
                }
                Some(LlmStreamEvent::Error(e)) => return Err(e),
                None => break,
            },
            _ = tokio::time::sleep(Duration::from_millis(100)) => {
                if cancel.load(Ordering::SeqCst) {
                    handle.abort();
                    return Err("cancelled".into());
                }
                if Instant::now() >= deadline {
                    handle.abort();
                    return Err("summarizer timed out".into());
                }
            }
        }
    }
    if structured_summary_valid(&text) {
        Ok((text.trim().to_string(), usage))
    } else {
        Err("summarizer returned an invalid structured summary".into())
    }
}

/// Hard budget backstop: truncate the largest message contents
/// (head+tail, labelled, pairing preserved) until the estimate
/// fits. Without this a verbatim tail of huge tool results stays
/// over the trigger and compaction re-fires every turn.
pub fn enforce_context_budget(messages: &mut [Value], budget_chars: usize) -> usize {
    let mut truncated = 0usize;
    // Bounded: label overhead must never spin this loop.
    for _ in 0..200 {
        let total = estimate_context_chars(messages);
        if total <= budget_chars {
            break;
        }
        let excess = total - budget_chars;
        let Some((index, len)) = messages
            .iter()
            .enumerate()
            .filter_map(|(i, m)| {
                m["content"]
                    .as_str()
                    .map(|c| (i, c.len()))
                    .filter(|(_, len)| *len > 800)
            })
            .max_by_key(|(_, len)| *len)
        else {
            break;
        };
        let target = len.saturating_sub(excess + 160).max(400);
        if target >= len {
            break;
        }
        let content = messages[index]["content"].as_str().unwrap().to_string();
        messages[index]["content"] = json!(format!(
            "{}\n[raxor compaction: content truncated from {len} chars to fit budget]",
            truncate_result(content, target)
        ));
        truncated += 1;
    }
    truncated
}

pub struct CompactionInfo {
    pub detail: String,
    pub summary: String,
    pub method: &'static str,
    pub before_chars: usize,
    pub after_chars: usize,
    pub messages_compacted: usize,
    /// Summarizer provider usage (token accounting); None for
    /// deterministic fallback / unreported usage.
    pub summarizer_usage: Option<LlmUsage>,
}

/// Structured compaction when estimated context exceeds the
/// trigger: older messages (system prefix and the last 6 retained,
/// tool pairing preserved) are replaced by one labelled summary
/// message in the OpenCode format. LLM summary first; deterministic
/// structured fallback on any summarizer failure. Provenance
/// (method, counts, chars before/after) rides in the summary
/// message header and the returned info for chat/Petri events.
pub async fn maybe_compact_structured(
    cfg: &LlmConfig,
    tools_cfg: &LlmToolsConfig,
    messages: &mut Vec<Value>,
    deadline: Instant,
    cancel: &AtomicBool,
) -> Option<CompactionInfo> {
    maybe_compact_structured_with(cfg, tools_cfg, messages, deadline, cancel, 0, None).await
}

/// `maybe_compact_structured` with the two signals the plain
/// messages-only estimate misses:
/// - `overhead_chars`: serialized tool schemas sent with every
///   request, counted against the trigger. Counted up to a
///   quarter of the trigger: beyond that the configured window
///   is infeasible for the toolset, and counting the full schema
///   would compact (thrash) every turn without ever making the
///   request fit — the overflow retry below is the backstop.
/// - `force_reason`: compact even below the estimate, to half
///   the current size. Used when the provider itself reported a
///   context overflow (its real window is smaller than the
///   configured one, so the normal trigger budget is known-wrong)
///   or when the last turn's reported input tokens project over
///   the trigger. Still respects `compaction_enabled`.
#[allow(clippy::too_many_arguments)]
pub async fn maybe_compact_structured_with(
    cfg: &LlmConfig,
    tools_cfg: &LlmToolsConfig,
    messages: &mut Vec<Value>,
    deadline: Instant,
    cancel: &AtomicBool,
    overhead_chars: usize,
    force_reason: Option<&str>,
) -> Option<CompactionInfo> {
    if !tools_cfg.compaction_enabled {
        return None;
    }
    let trigger = tools_cfg.compaction_trigger_chars();
    let before = estimate_context_chars(messages);
    let message_budget = trigger - overhead_chars.min(trigger / 4);
    if force_reason.is_none() && before <= message_budget {
        return None;
    }
    // Forced: the configured trigger just proved too optimistic
    // (or usage says it will), so target half the current size —
    // a retry at ~the same size would overflow again.
    let budget = if force_reason.is_some() {
        message_budget.min((before / 2).max(1_000))
    } else {
        message_budget
    };
    let forced_note = force_reason
        .map(|r| format!("; forced compaction: {r}"))
        .unwrap_or_default();
    let system_prefix = messages
        .iter()
        .take_while(|m| m["role"] == "system")
        .count();
    // Retain recent turns verbatim: at least the last 6 messages,
    // expanded to include the last user turn whole when that tail
    // stays within 40% of the trigger budget. Expand backwards so
    // the tail never starts with an orphan tool result.
    let mut tail_start = messages.len().saturating_sub(6).max(system_prefix);
    if let Some(last_user) = messages.iter().rposition(|m| m["role"] == "user") {
        if last_user >= system_prefix && last_user < tail_start {
            let tail_chars: usize = messages[last_user..].iter().map(message_chars).sum();
            if tail_chars <= budget * 2 / 5 {
                tail_start = last_user;
            }
        }
    }
    while tail_start > system_prefix && messages[tail_start]["role"] == "tool" {
        tail_start -= 1;
    }
    if tail_start <= system_prefix {
        // Nothing summarizable: deterministic truncation only.
        let mut detail = compact_messages(messages, budget)
            .unwrap_or_else(|| "context compacted (deterministic truncation)".into());
        detail.push_str(&forced_note);
        // Truncation/dropping may have removed the sole user turn
        // (or the history never had one): the compacted history
        // handed back for the next provider request must still
        // carry a user query.
        ensure_user_query(messages);
        let enforced = enforce_context_budget(messages, budget);
        if enforced > 0 {
            detail.push_str(&format!(
                "; budget enforced by truncating {enforced} large message(s)"
            ));
        }
        return Some(CompactionInfo {
            detail,
            summary: String::new(),
            method: "deterministic_truncation",
            before_chars: before,
            after_chars: estimate_context_chars(messages),
            messages_compacted: 0,
            summarizer_usage: None,
        });
    }
    let head: Vec<Value> = messages[system_prefix..tail_start].to_vec();
    let remaining = deadline.saturating_duration_since(Instant::now());
    let timeout = Duration::from_secs(tools_cfg.per_turn_timeout_secs)
        .min(remaining)
        .min(Duration::from_secs(300));
    let (summary, method, summarizer_usage) = if timeout.is_zero() {
        (
            deterministic_structured_summary(&head),
            "deterministic_fallback",
            None,
        )
    } else {
        match summarize_with_llm(cfg, tools_cfg, &head, timeout, cancel).await {
            Ok((summary, usage)) => (summary, "llm_summary", usage),
            Err(_) => (
                deterministic_structured_summary(&head),
                "deterministic_fallback",
                None,
            ),
        }
    };
    let compacted = head.len();
    let header = format!(
        "[raxor compaction: {compacted} older message(s) compacted at ~{before} chars \
         (trigger {trigger} chars = {}% of {}-token context window, ~4 chars/token estimate, \
         budget {budget} chars{forced_note}); \
         method={method}; structured summary follows — exact prior tool outputs are not \
         retained, re-read files with tools when needed]",
        tools_cfg.compaction_trigger_percent, tools_cfg.context_window_tokens
    );
    let summary_message = json!({
        "role": "system",
        "content": format!("{header}\n{summary}"),
    });
    let tail: Vec<Value> = messages[tail_start..].to_vec();
    // Preserve the first user objective verbatim (capped) right
    // after the system prefix, before the summary: stable prefix
    // for provider cache reuse, and the coding goal/code state
    // anchor survives compaction exactly instead of paraphrased.
    let first_user = head
        .iter()
        .find(|m| m["role"] == "user" && user_message_has_query(m))
        .and_then(|m| m["content"].as_str())
        .map(|text| json!({"role": "user", "content": truncate_result(text.to_string(), 4_000)}));
    messages.truncate(system_prefix);
    if let Some(first_user) = first_user {
        messages.push(first_user);
    }
    messages.push(summary_message);
    messages.extend(tail);
    // The head just summarized may have held the sole user turn
    // (retained tail is assistant/tool only): without a synthetic
    // continue turn the next provider request is user-less and
    // oMLX chat templates reject it with HTTP 400. Inserted after
    // the system prefix + summary, before the retained tail.
    ensure_user_query(messages);
    // Still over (huge verbatim tail): deterministic truncation,
    // then hard budget enforcement so compaction does not re-fire
    // every turn.
    let mut extra = String::new();
    if estimate_context_chars(messages) > budget {
        if let Some(d) = compact_messages(messages, budget) {
            extra = format!("; {d}");
        }
        let enforced = enforce_context_budget(messages, budget);
        if enforced > 0 {
            extra.push_str(&format!(
                "; budget enforced by truncating {enforced} large message(s)"
            ));
        }
    }
    let after = estimate_context_chars(messages);
    Some(CompactionInfo {
        detail: format!(
            "context compacted ({method}): {compacted} message(s), ~{before} -> ~{after} chars \
             (trigger {trigger}, budget {budget}){forced_note}{extra}"
        ),
        summary,
        method,
        before_chars: before,
        after_chars: after,
        messages_compacted: compacted,
        summarizer_usage,
    })
}

// ---------- malformed tool-call recovery ----------
// Some local models (oMLX/MLX-LM served Qwen etc.) emit the tool
// call as plain text with finish_reason=stop instead of structured
// tool_calls: `<function=bash><parameter=command>…</parameter>
// </function></tool_call>`, orphan `</parameter>` tags plus a
// `{"command": …}` JSON blob, `<invoke name=…>`, or a JSON
// {"name":…,"arguments":{…}}. Unrecovered, the turn exits quietly
// and nothing runs (LI 2026-12-27). Detect, repair what is
// unambiguous, otherwise nudge the model to re-emit structured —
// bounded, always with a visible note, never a silent exit.

/// Tool-call-like markup in assistant text (not a structured call).
pub fn looks_like_malformed_tool_call(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    [
        "<tool_call",
        "</tool_call>",
        "<function=",
        "<function ",
        "</function>",
        "<parameter=",
        "<parameter ",
        "</parameter>",
        "<invoke ",
        "</invoke>",
        "[tool_call]",
        "<|tool_call|>",
    ]
    .iter()
    .any(|marker| t.contains(marker))
        || (t.contains("\"command\"") && t.contains('{') && t.contains('}'))
}

/// Extract `<parameter=key>value</parameter>` and
/// `<parameter name="key">value</parameter>` pairs.
fn extract_parameters(text: &str) -> Vec<(String, String)> {
    let lower = text.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut pos = 0usize;
    while let Some(rel) = lower[pos..].find("<parameter") {
        let start = pos + rel;
        let Some(gt_rel) = text[start..].find('>') else {
            break;
        };
        let tag = &text[start..start + gt_rel];
        let key = tag
            .split_once('=')
            .map(|(_, rest)| {
                rest.trim()
                    .trim_matches(['"', '\''])
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .trim_matches(['"', '\''])
                    .to_string()
            })
            .unwrap_or_default();
        let value_start = start + gt_rel + 1;
        let value_end = lower[value_start..]
            .find("</parameter>")
            .map(|i| value_start + i)
            .unwrap_or(text.len());
        if !key.is_empty() {
            out.push((key, text[value_start..value_end].trim().to_string()));
        }
        pos = value_end;
    }
    out
}

fn coerce_param_value(raw: &str) -> Value {
    let trimmed = raw.trim();
    if let Ok(n) = trimmed.parse::<i64>() {
        return json!(n);
    }
    if let Ok(n) = trimmed.parse::<f64>() {
        if trimmed.chars().any(|c| c.is_ascii_digit()) {
            return json!(n);
        }
    }
    match trimmed {
        "true" => json!(true),
        "false" => json!(false),
        _ => serde_json::from_str::<Value>(trimmed)
            .ok()
            .filter(|v| v.is_object() || v.is_array())
            .unwrap_or_else(|| json!(trimmed)),
    }
}

/// Repair common malformed-quote JSON from local models: smart/
/// curly quotes, single-quoted strings, trailing commas. Returns
/// None when the text is not plausibly JSON after repair.
pub fn repair_json_text(text: &str) -> Option<Value> {
    if let Ok(v) = serde_json::from_str::<Value>(text) {
        return Some(v);
    }
    let mut repaired: String = text
        .chars()
        .map(|c| match c {
            '\u{201c}' | '\u{201d}' | '\u{201e}' | '\u{00ab}' | '\u{00bb}' => '"',
            '\u{2018}' | '\u{2019}' => '\'',
            other => other,
        })
        .collect();
    // Single-quoted strings -> double-quoted (escape inner doubles).
    if repaired.contains('\'') {
        let mut out = String::with_capacity(repaired.len());
        let mut in_single = false;
        let mut in_double = false;
        let mut esc = false;
        for c in repaired.chars() {
            if esc {
                out.push(c);
                esc = false;
                continue;
            }
            match c {
                '\\' if in_single || in_double => {
                    out.push(c);
                    esc = true;
                }
                '"' if in_single => out.push_str("\\\""),
                '"' => {
                    in_double = !in_double;
                    out.push(c);
                }
                '\'' if !in_double => {
                    in_single = !in_single;
                    out.push('"');
                }
                _ => out.push(c),
            }
        }
        repaired = out;
    }
    // Trailing commas before } or ].
    let mut cleaned = String::with_capacity(repaired.len());
    let chars: Vec<char> = repaired.chars().collect();
    for (i, c) in chars.iter().enumerate() {
        if *c == ',' {
            let next = chars[i + 1..].iter().find(|c| !c.is_whitespace());
            if matches!(next, Some('}') | Some(']')) {
                continue;
            }
        }
        cleaned.push(*c);
    }
    serde_json::from_str::<Value>(&cleaned).ok()
}

/// First balanced `{…}` JSON object in `text` that parses
/// (after malformed-quote repair). Char-based so curly quotes
/// count as string delimiters and braces inside command strings
/// (e.g. `mkdir -p src/{a,b}`) do not break balancing.
fn first_json_object(text: &str) -> Option<Value> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    for (si, (start, c)) in chars.iter().enumerate() {
        if *c != '{' {
            continue;
        }
        let (mut depth, mut in_str, mut esc) = (0i32, false, false);
        for (end, ch) in &chars[si..] {
            if esc {
                esc = false;
                continue;
            }
            match ch {
                '\\' if in_str => esc = true,
                '"' | '\u{201c}' | '\u{201d}' => in_str = !in_str,
                '{' if !in_str => depth += 1,
                '}' if !in_str => {
                    depth -= 1;
                    if depth == 0 {
                        if let Some(v) = repair_json_text(&text[*start..=*end]) {
                            if v.is_object() {
                                return Some(v);
                            }
                        }
                        break;
                    }
                }
                _ => {}
            }
        }
    }
    None
}

/// Repair malformed tool-call text into structured calls. Only
/// unambiguous shapes whose tool name is actually available;
/// anything else returns None and the caller nudges the model.
/// Models trained on other harnesses emit `apply_patch` (and a
/// `diff`/`input` argument) for the patch builtin.
fn canonical_tool_name(name: &str) -> &str {
    if name == "apply_patch" {
        "patch"
    } else {
        name
    }
}

fn normalize_patch_args(name: &str, args: &mut serde_json::Map<String, Value>) {
    if name == "patch" && !args.contains_key("patch") {
        for key in ["diff", "input", "content"] {
            if let Some(v) = args.remove(key) {
                args.insert("patch".into(), v);
                break;
            }
        }
    }
}

pub fn recover_malformed_tool_calls(text: &str, available: &[String]) -> Option<Vec<LlmToolCall>> {
    let has = |name: &str| available.iter().any(|a| a == name);
    let params = extract_parameters(text);
    let lower = text.to_ascii_lowercase();

    // <function=name>…</function> / <function name="name"> /
    // <invoke name="name">…</invoke>
    for marker in ["<function=", "<function ", "<invoke "] {
        if let Some(rel) = lower.find(marker) {
            let rest = &text[rel + marker.len()..];
            let name: String = rest
                .trim_start()
                .trim_start_matches("name=")
                .trim_start_matches(['"', '\''])
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .collect();
            let name = canonical_tool_name(&name).to_string();
            if has(&name) && !params.is_empty() {
                let mut args = serde_json::Map::new();
                for (k, v) in &params {
                    // bash timeout parameter is milliseconds in the
                    // wild (LI's model: <parameter=timeout>100000).
                    // A patch diff must stay a raw string (never
                    // JSON-coerced).
                    if name == "patch" && matches!(k.as_str(), "patch" | "diff" | "input") {
                        args.insert("patch".into(), json!(v));
                        continue;
                    }
                    let key = if name == "bash" && k == "timeout" {
                        "timeout_ms"
                    } else {
                        k.as_str()
                    };
                    args.insert(key.to_string(), coerce_param_value(v));
                }
                normalize_patch_args(&name, &mut args);
                return Some(vec![LlmToolCall {
                    id: "recovered-1".into(),
                    name,
                    arguments: Value::Object(args).to_string(),
                }]);
            }
        }
    }

    // JSON shapes: {"name"|"tool": …, "arguments"|"parameters": {…}}
    // or a bare {"command": …} (bash), possibly beside orphan
    // parameter tags carrying e.g. timeout.
    if let Some(obj) = first_json_object(text) {
        let name = obj["name"]
            .as_str()
            .or_else(|| obj["tool"].as_str())
            .map(str::to_string);
        if let Some(name) = name {
            let name = canonical_tool_name(&name).to_string();
            if has(&name) {
                let args = obj
                    .get("arguments")
                    .or_else(|| obj.get("parameters"))
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let args = if let Some(s) = args.as_str() {
                    serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!({}))
                } else {
                    args
                };
                if let Value::Object(mut map) = args {
                    normalize_patch_args(&name, &mut map);
                    return Some(vec![LlmToolCall {
                        id: "recovered-1".into(),
                        name,
                        arguments: Value::Object(map).to_string(),
                    }]);
                }
            }
            return None;
        }
        if let Some(patch) = obj["patch"].as_str().or_else(|| obj["diff"].as_str()) {
            if has("patch") && patch.contains("@@") {
                return Some(vec![LlmToolCall {
                    id: "recovered-1".into(),
                    name: "patch".into(),
                    arguments: json!({"patch": patch}).to_string(),
                }]);
            }
        }
        if let Some(command) = obj["command"].as_str() {
            if has("bash") && !command.trim().is_empty() {
                let mut args = serde_json::Map::new();
                args.insert("command".into(), json!(command));
                if let Some(t) = obj.get("timeout_ms").or_else(|| obj.get("timeout")) {
                    args.insert("timeout_ms".into(), t.clone());
                } else if let Some((_, v)) = params
                    .iter()
                    .find(|(k, _)| k == "timeout" || k == "timeout_ms")
                {
                    args.insert("timeout_ms".into(), coerce_param_value(v));
                }
                return Some(vec![LlmToolCall {
                    id: "recovered-1".into(),
                    name: "bash".into(),
                    arguments: Value::Object(args).to_string(),
                }]);
            }
        }
    }

    // Orphan parameters only, with a patch parameter -> patch.
    if has("patch") {
        if let Some((_, patch)) = params
            .iter()
            .find(|(k, _)| matches!(k.as_str(), "patch" | "diff" | "input"))
        {
            if patch.contains("@@") {
                return Some(vec![LlmToolCall {
                    id: "recovered-1".into(),
                    name: "patch".into(),
                    arguments: json!({"patch": patch}).to_string(),
                }]);
            }
        }
    }
    // Orphan parameters only, with a command parameter -> bash.
    if has("bash") {
        if let Some((_, command)) = params.iter().find(|(k, _)| k == "command") {
            if !command.trim().is_empty() {
                let mut args = serde_json::Map::new();
                args.insert("command".into(), json!(command));
                if let Some((_, v)) = params
                    .iter()
                    .find(|(k, _)| k == "timeout" || k == "timeout_ms")
                {
                    args.insert("timeout_ms".into(), coerce_param_value(v));
                }
                return Some(vec![LlmToolCall {
                    id: "recovered-1".into(),
                    name: "bash".into(),
                    arguments: Value::Object(args).to_string(),
                }]);
            }
        }
    }
    None
}

// ---------- the loop ----------

/// Steer v1 (LI 2026-12-28): a user message sent while a
/// direct-LLM run is working, injected at the next turn
/// boundary (between tool iterations / before the next provider
/// request). Never aborts a running tool or provider request.
/// ACP/workflow profiles have no steer channel and keep queue.
#[derive(Debug, Clone)]
pub struct SteerMessage {
    pub id: String,
    pub text: String,
}

/// Shared inbox: REST pushes, the loop drains at boundaries.
pub type SteerInbox = Arc<std::sync::Mutex<Vec<SteerMessage>>>;

pub fn new_steer_inbox() -> SteerInbox {
    Arc::new(std::sync::Mutex::new(Vec::new()))
}

pub fn steer_push(inbox: &SteerInbox, msg: SteerMessage) -> usize {
    let mut guard = inbox.lock().unwrap_or_else(|e| e.into_inner());
    guard.push(msg);
    guard.len()
}

pub fn steer_drain(inbox: &SteerInbox) -> Vec<SteerMessage> {
    let mut guard = inbox.lock().unwrap_or_else(|e| e.into_inner());
    std::mem::take(&mut *guard)
}

pub fn steer_pending(inbox: &SteerInbox) -> usize {
    inbox.lock().unwrap_or_else(|e| e.into_inner()).len()
}

/// Register a live LLM loop's steer inbox for its conversation.
/// Call BEFORE tool preparation (MCP spawn can take seconds):
/// registering after prepare left a window where the UI showed a
/// running direct-LLM run but steer 409'd (LI 2026-12-28).
/// Latest run wins when runs overlap in one conversation.
pub fn register_steer(st: &crate::AppState, conversation_id: &str, run_id: &str) -> SteerInbox {
    let inbox = new_steer_inbox();
    st.llm_steer
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            conversation_id.to_string(),
            (run_id.to_string(), inbox.clone()),
        );
    inbox
}

/// Unregister only if this run still owns the entry (a newer
/// overlapping run's inbox must survive this run settling).
pub fn unregister_steer(st: &crate::AppState, conversation_id: &str, run_id: &str) {
    let mut registry = st.llm_steer.lock().unwrap_or_else(|e| e.into_inner());
    if registry
        .get(conversation_id)
        .map(|(rid, _)| rid == run_id)
        .unwrap_or(false)
    {
        registry.remove(conversation_id);
    }
}

/// Append drained steer messages as labelled user turns.
/// Returns how many were applied.
pub fn apply_steer_messages(messages: &mut Vec<Value>, drained: &[SteerMessage]) -> usize {
    for msg in drained {
        messages.push(json!({
            "role": "user",
            "content": format!(
                "[steering message from the user, sent while you \
                 were working — incorporate it now. Do not restart \
                 completed work unless it explicitly says so; if it \
                 contradicts the original request, the steering \
                 message wins.]\n{}",
                msg.text
            ),
        }));
    }
    drained.len()
}

#[derive(Debug, Clone)]
pub enum LoopEvent {
    Delta(String),
    Reasoning(String),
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
        summary: String,
        method: &'static str,
        before_chars: usize,
        after_chars: usize,
        messages_compacted: usize,
    },
    Retry {
        turn: usize,
        attempt: usize,
        detail: String,
    },
    /// RSI coordinator intervention (docs/RSI-COORDINATOR.md):
    /// live stall verdict with evidence ledger; bridge
    /// persists it as a visible raxor.notice part.
    RsiNotice {
        detail: String,
    },
    /// Transient waiting status (prefill heartbeat): visible in
    /// chat while a local model prefills a large KV cache, never
    /// persisted as conversation content.
    Status {
        turn: usize,
        phase: &'static str,
        detail: String,
        elapsed_secs: u64,
        estimated_input_tokens: usize,
    },
    TurnUsage {
        turn: usize,
        usage: Option<LlmUsage>,
        model: Option<String>,
    },
    /// Live context occupancy for the UI ring: emitted before
    /// every provider attempt (projected/estimated, the same
    /// number the compaction trigger compares) and after every
    /// turn the provider reports `input_tokens` for.
    Context {
        turn: usize,
        tokens: u64,
        source: &'static str,
        limit_tokens: usize,
        trigger_tokens: usize,
    },
    /// Steer applied at a turn boundary: bridge persists it as a
    /// labelled user message + data part (chat/Petri/context
    /// version bump — user input is state-changing).
    SteerApplied {
        id: String,
        text: String,
        turn: usize,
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
    /// Timeout / iteration-cap stops keep progress in the
    /// conversation; the user can resume with "continue".
    pub fn resumable(&self) -> bool {
        matches!(self, LoopError::Timeout(_) | LoopError::IterationCap(_))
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
    /// Human label for the deadline in timeout messages (profile
    /// execution deadline vs workflow transition timeout).
    pub deadline_label: String,
    pub cancel: Arc<AtomicBool>,
    /// Steer v1 inbox; `Some` only for direct-LLM chat runs.
    /// Workflow/autonomous loops pass `None` (queue semantics).
    pub steer: Option<SteerInbox>,
}

/// Head+tail truncation: beginnings carry structure, endings
/// carry errors/summaries — keep both, label the elision.
fn truncate_result(content: String, cap: usize) -> String {
    let total = content.chars().count();
    if total <= cap {
        return content;
    }
    let head_cap = cap * 7 / 10;
    let tail_cap = cap - head_cap;
    let head: String = content.chars().take(head_cap).collect();
    let tail: String = content.chars().skip(total - tail_cap).collect();
    format!(
        "{head}\n[tool result truncated: {} of {total} chars elided;          re-read in chunks (offset/limit) or narrow the query instead of          requesting the whole output]\n{tail}",
        total - cap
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
/// Transient provider failures worth retrying (rate limit, 5xx,
/// transport): matched on the provider error text, which carries
/// the HTTP status / transport cause. Auth/config/unsupported
/// errors are never retried.
pub fn retryable_provider_error(message: &str) -> bool {
    let m = message.to_lowercase();
    [
        "429",
        "500",
        "502",
        "503",
        "504",
        "rate limit",
        "timed out",
        "timeout",
        "connection",
        "temporarily",
        "overloaded",
        "eof",
        "error decoding response body",
        "incomplete message",
        "connection reset",
    ]
    .iter()
    .any(|needle| m.contains(needle))
        && !m.contains("401")
        && !m.contains("403")
}

/// Emit the usual compaction provenance: summarizer usage as a
/// turn-0 usage row, then the Compaction event (chat/Petri).
async fn send_compaction_events(events: &mpsc::Sender<LoopEvent>, info: &CompactionInfo) {
    if info.summarizer_usage.is_some() {
        let _ = events
            .send(LoopEvent::TurnUsage {
                turn: 0,
                usage: info.summarizer_usage,
                model: None,
            })
            .await;
    }
    let _ = events
        .send(LoopEvent::Compaction {
            detail: info.detail.clone(),
            summary: info.summary.clone(),
            method: info.method,
            before_chars: info.before_chars,
            after_chars: info.after_chars,
            messages_compacted: info.messages_compacted,
        })
        .await;
}

/// Adaptive context budget: when observed prefill (request ->
/// first token) is slow for the context size sent, lower the
/// compaction trigger for later turns so the working set shrinks
/// before the memory guard throttles harder. Pure for tests.
pub fn adaptive_trigger_percent(
    current: usize,
    prefill_secs: f64,
    estimated_input_tokens: usize,
) -> Option<usize> {
    adaptive_trigger_percent_floor(current, prefill_secs, estimated_input_tokens, 40)
}

/// Local mode floor 35%: Qwen run 2026-12-28 showed a 20% floor
/// compacting every 2-5 turns (summarizer cost + detail loss)
/// when slow prefill was model size, not context size. 35% of
/// the effective window still compacts well before KV stall.
/// Cloud/non-local keeps the historical 40% floor.
pub fn adaptive_trigger_percent_floor(
    current: usize,
    prefill_secs: f64,
    estimated_input_tokens: usize,
    floor: usize,
) -> Option<usize> {
    let slow = prefill_secs >= 30.0
        || (prefill_secs >= 15.0 && estimated_input_tokens >= 16_000)
        || (prefill_secs >= 8.0 && estimated_input_tokens >= 32_000);
    if slow && current > floor {
        Some(current.saturating_sub(10).max(floor))
    } else {
        None
    }
}

// ---------- local-model harness help v1 (2026-12-28) ----------
// Small local models studying a library burn context re-reading
// the same files, grep floods, and slow KV prefill. Scoped v1,
// local_mode gated where result semantics change.

/// FNV-1a 64-bit content hash (digest cache key material; not
/// cryptographic, only change detection within one run).
pub fn content_hash(text: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// One cached readonly tool result for the digest cache.
#[derive(Debug, Clone)]
pub struct DigestEntry {
    pub hash: String,
    pub turn: usize,
    pub chars: usize,
    pub lines: usize,
    pub summary: String,
}

pub fn digest_summary(content: &str) -> String {
    let mut lines = content.lines().filter(|l| !l.trim().is_empty());
    let head: Vec<String> = lines
        .by_ref()
        .take(3)
        .map(|l| l.trim().chars().take(160).collect())
        .collect();
    head.join(" | ")
}

/// Digest decision for a repeated readonly call: unchanged ->
/// stub (summary only), changed -> full text with a changed
/// prefix, first sight -> full text. Returns (content, entry).
pub fn digest_apply(
    previous: Option<&DigestEntry>,
    content: String,
    turn: usize,
) -> (String, DigestEntry) {
    let entry = DigestEntry {
        hash: content_hash(&content),
        turn,
        chars: content.chars().count(),
        lines: content.lines().count(),
        summary: digest_summary(&content),
    };
    match previous {
        Some(prev) if prev.hash == entry.hash => (
            format!(
                "[raxor digest] unchanged since turn {} (hash {}, \
                 {} chars, {} lines) — not re-sent to save context. \
                 Summary: {}. Use offset/limit or different \
                 arguments if you need the full text again.",
                prev.turn, entry.hash, entry.chars, entry.lines, entry.summary
            ),
            entry,
        ),
        Some(prev) => (
            format!(
                "[raxor digest] changed since turn {} (hash {} -> {}).\n{}",
                prev.turn, prev.hash, entry.hash, content
            ),
            entry,
        ),
        None => (content, entry),
    }
}

/// Outline-first read help: symbol/heading lines with numbers,
/// capped, so a capped read still maps the whole file.
pub fn outline_lines(lines: &[&str], cap: usize) -> Vec<String> {
    const MARKERS: &[&str] = &[
        "fn ",
        "pub fn",
        "async fn",
        "struct ",
        "enum ",
        "trait ",
        "impl ",
        "class ",
        "def ",
        "function ",
        "interface ",
        "export ",
        "# ",
        "## ",
    ];
    let mut out = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if MARKERS.iter().any(|m| trimmed.starts_with(m)) {
            out.push(format!(
                "{}: {}",
                i + 1,
                trimmed.chars().take(120).collect::<String>()
            ));
            if out.len() >= cap {
                break;
            }
        }
    }
    out
}

/// Repeated-read streak nudge: many readonly calls without a
/// write means studying without producing. Only when write
/// tools are offered (readonly tasks are legitimate).
///
/// Readonly bash classification (LI 2026-12-28 chat.log): the model
/// studied via `bash cat/grep/sed` for 36 steps, bypassing read/grep
/// digest cache, caps and the read-streak nudge because bash effect
/// is Shell. A command whose every segment is a known readonly
/// inspection command (no redirection, substitution, or chaining
/// into writers) counts as readonly for digest/streak purposes.
/// Approval/effect classification is unchanged (still Shell).
pub fn bash_is_readonly(command: &str) -> bool {
    if command.contains(['>', '<', '`']) || command.contains("$(") {
        return false;
    }
    const READONLY: &[&str] = &[
        "cat",
        "ls",
        "grep",
        "rg",
        "sed",
        "head",
        "tail",
        "find",
        "echo",
        "which",
        "pwd",
        "wc",
        "file",
        "stat",
        "diff",
        "sort",
        "uniq",
        "cut",
        "tr",
        "awk",
        "jq",
        "tree",
        "du",
        "df",
        "env",
        "printenv",
        "date",
        "uname",
        "basename",
        "dirname",
        "realpath",
        "readlink",
        "md5sum",
        "sha256sum",
        "shasum",
    ];
    let mut any = false;
    for segment in command
        .split([';', '|'])
        .flat_map(|s| s.split("&&"))
        .flat_map(|s| s.split("||"))
    {
        let seg = segment.trim().trim_start_matches("2>/dev/null").trim();
        if seg.is_empty() {
            continue;
        }
        // strip leading env assignments / timeout wrapper
        let mut words = seg.split_whitespace().peekable();
        while matches!(words.peek(), Some(w) if w.contains('=') && !w.starts_with('-')) {
            words.next();
        }
        let Some(first) = words.next() else { continue };
        let base = first.rsplit('/').next().unwrap_or(first);
        let ok = if READONLY.contains(&base) {
            // sed -i / awk writing / find -exec|-delete mutate
            !seg.contains(" -i")
                && !seg.contains("-exec")
                && !seg.contains("-delete")
                && !seg.contains("system(")
        } else if base == "npm" || base == "pnpm" || base == "yarn" {
            matches!(
                words.next(),
                Some("view" | "ping" | "ls" | "list" | "outdated" | "--version" | "-v")
            )
        } else if base == "git" {
            matches!(
                words.next(),
                Some("status" | "diff" | "log" | "show" | "branch" | "rev-parse" | "ls-files")
            )
        } else if base == "node" || base == "python3" || base == "python" {
            matches!(words.next(), Some("--version" | "-v" | "-V"))
        } else {
            false
        };
        if !ok {
            return false;
        }
        any = true;
    }
    any
}

pub fn read_streak_nudge(streak: usize, has_write_tools: bool, local_mode: bool) -> Option<String> {
    // Local models fall into study loops that burn scarce KV;
    // checkpoint twice as often. Cloud interval unchanged.
    let interval = if local_mode { 6 } else { 12 };
    if has_write_tools && streak > 0 && streak.is_multiple_of(interval) {
        Some(format!(
            "[raxor harness] {streak} read-only tool calls since the \
             last write. You likely have enough context: start \
             writing code (edit/patch/write) or give the answer \
             instead of reading more files. Re-reads of unchanged \
             files return a digest stub in local mode."
        ))
    } else {
        None
    }
}

/// Prefill-cost-aware tool-result cap: slow observed prefill
/// shrinks what each tool result may add to the next request.
pub fn prefill_aware_result_cap(
    configured: usize,
    local_mode: bool,
    last_prefill_secs: Option<f64>,
) -> usize {
    if !local_mode {
        return configured;
    }
    match last_prefill_secs {
        Some(secs) if secs >= 30.0 => configured.min(4_000),
        Some(secs) if secs >= 15.0 => configured.min(8_000),
        _ => configured,
    }
}

/// Adaptive trigger lowering budget: floor 40% (in
/// adaptive_trigger_percent) and at most 2 lowerings per run,
/// so a slow local model does not ratchet 80->70->60->50->40
/// with a notice every turn.
pub fn adaptive_lowering_allowed(lowerings_so_far: usize) -> bool {
    lowerings_so_far < 2
}

/// Local mode may lower up to 4 times (to the 35% floor);
/// non-local keeps the historical budget of 2.
pub fn adaptive_lowering_allowed_for(lowerings_so_far: usize, local_mode: bool) -> bool {
    lowerings_so_far < if local_mode { 4 } else { 2 }
}

/// Local mode only: digest large OLD tool-call arguments in the
/// provider history. A `write` call carries the whole file in
/// `arguments`; keeping every written file in KV makes each later
/// prefill grow by the file size (observed 2026-12-28: context
/// 6.6k -> 15k tokens over five file writes, then prefill stall).
/// The file itself is on disk / in the working set; history only
/// needs path + size + hash. The most recent assistant tool-call
/// message is kept intact. Returns messages changed.
/// Non-local (cloud) history is never rewritten this way.
pub fn digest_old_tool_call_args(messages: &mut [Value]) -> usize {
    let last_tool_msg = messages.iter().rposition(|m| m["tool_calls"].is_array());
    let mut changed = 0usize;
    for (i, m) in messages.iter_mut().enumerate() {
        if Some(i) == last_tool_msg {
            continue;
        }
        let Some(calls) = m["tool_calls"].as_array_mut() else {
            continue;
        };
        for call in calls.iter_mut() {
            let name = call["function"]["name"].as_str().unwrap_or("").to_string();
            let Some(args) = call["function"]["arguments"].as_str().map(str::to_string) else {
                continue;
            };
            if args.chars().count() <= 2_000 || args.contains("[raxor digest]") {
                continue;
            }
            let parsed: Value = serde_json::from_str(&args).unwrap_or(Value::Null);
            let path = parsed["path"].as_str().unwrap_or("");
            let head: String = args.chars().take(160).collect();
            let digest = json!({
                "raxor_digest": format!(
                    "[raxor digest] {name} arguments digested in local mode:                      {} chars, hash {}, path {path:?}; full content is on                      disk / recallable, re-read the file if needed. head: {head}",
                    args.chars().count(),
                    content_hash(&args),
                )
            })
            .to_string();
            call["function"]["arguments"] = json!(digest);
            changed += 1;
        }
    }
    changed
}

// ---------- oMLX memory-limit coding support (2026-12-28) ----------
// LI's oMLX logs: advertised 1M window, 53k used, prefill already
// throttled at a 28GB ceiling; prefix cache reused 2,048/15,743
// tokens (diverging at 2,738); aborted requests re-prefilled
// ~13k tokens near from scratch. Coding within that limit needs
// the harness to hold less in KV: stable prefix (cache reuse),
// materially-smaller retries only, working-set digests instead
// of full files, large results externalized to the token lake
// with recall references, and delegate/workflow offload.

/// Canonical JSON: object keys sorted at every depth, so equal
/// tool schemas serialize byte-identically (prefix-cache reuse)
/// regardless of MCP discovery / schema key order.
pub fn canonical_json_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = serde_json::Map::new();
            for key in keys {
                out.insert(key.clone(), canonical_json_value(&map[key]));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical_json_value).collect()),
        other => other.clone(),
    }
}

/// Stable-prefix discipline for initial message assembly: all
/// system messages first (original relative order), exact
/// duplicate system messages dropped, everything else in
/// original order. Volatile content (steer, nudges, working-set
/// deltas) is appended at the tail by the loop and never moved
/// into the prefix, so the provider prefix cache can reuse
/// system + tools + early history across turns. Returns how
/// many messages were moved/dropped.
pub fn canonicalize_stable_prefix(messages: &mut Vec<Value>) -> usize {
    let mut systems: Vec<Value> = Vec::new();
    let mut rest: Vec<Value> = Vec::new();
    let mut changed = 0usize;
    for (index, message) in messages.drain(..).enumerate() {
        if message["role"] == "system" {
            if systems.iter().any(|m| m == &message) {
                changed += 1;
                continue;
            }
            if index != systems.len() {
                changed += 1;
            }
            systems.push(message);
        } else {
            rest.push(message);
        }
    }
    systems.extend(rest);
    *messages = systems;
    changed
}

/// A retry after stall/overflow is only worth its re-prefill
/// when compaction made the request materially smaller (at
/// least 25% fewer chars). Same-size retries under a memory
/// guard just re-throttle (oMLX abort/re-prefill loop in LI's
/// logs); those stop resumably instead.
pub fn materially_smaller(before_chars: usize, after_chars: usize) -> bool {
    before_chars > 0 && after_chars.saturating_mul(4) <= before_chars.saturating_mul(3)
}

/// One file in the coding working set: outline + digest only,
/// never full content. The model re-reads a section on demand.
#[derive(Debug, Clone)]
pub struct WorkingFile {
    pub hash: String,
    pub outline: Vec<String>,
    pub summary: String,
    pub last_turn: usize,
    pub modified: bool,
}

/// Coding working set tracked by the harness across a run:
/// files read/edited (outline+digest), externalized-result
/// references. Delta snapshots are appended at the tail (stable
/// prefix untouched) so the model knows what it already studied
/// without holding file bodies in KV cache.
#[derive(Debug, Default)]
pub struct WorkingSet {
    pub files: std::collections::BTreeMap<String, WorkingFile>,
    pub external_refs: Vec<String>,
    dirty_files: std::collections::BTreeSet<String>,
    dirty_refs: Vec<String>,
    pub version: usize,
}

impl WorkingSet {
    pub fn observe_file(&mut self, path: &str, content: &str, turn: usize, modified: bool) {
        let lines: Vec<&str> = content.lines().collect();
        let entry = WorkingFile {
            hash: content_hash(content),
            outline: outline_lines(&lines, 12),
            summary: digest_summary(content),
            last_turn: turn,
            modified,
        };
        let changed = self
            .files
            .get(path)
            .is_none_or(|old| old.hash != entry.hash || old.modified != modified);
        self.files.insert(path.to_string(), entry);
        if changed {
            self.dirty_files.insert(path.to_string());
        }
    }

    pub fn observe_ref(&mut self, reference: &str) {
        if !self.external_refs.iter().any(|r| r == reference) {
            self.external_refs.push(reference.to_string());
            self.dirty_refs.push(reference.to_string());
        }
    }

    /// Delta snapshot since the last injection, capped. `None`
    /// when nothing changed (no token spend on repeats).
    pub fn delta_snapshot(&mut self, cap_chars: usize) -> Option<String> {
        if self.dirty_files.is_empty() && self.dirty_refs.is_empty() {
            return None;
        }
        self.version += 1;
        let mut out = format!(
            "[raxor working set v{}] Files studied/changed (outline+digest \
             only; re-read a section with read offset/limit when exact \
             code matters, recall externalized results by ref):",
            self.version
        );
        for path in std::mem::take(&mut self.dirty_files) {
            if let Some(file) = self.files.get(&path) {
                out.push_str(&format!(
                    "\n- {path} (turn {}, hash {}, {}{}) {}",
                    file.last_turn,
                    file.hash,
                    if file.modified { "modified, " } else { "" },
                    if file.outline.is_empty() {
                        String::new()
                    } else {
                        format!("outline: {}", file.outline.join("; "))
                    },
                    file.summary,
                ));
            }
        }
        for reference in std::mem::take(&mut self.dirty_refs) {
            out.push_str(&format!("\n- externalized result ref: {reference}"));
        }
        if out.chars().count() > cap_chars {
            out = truncate_result(out, cap_chars);
        }
        Some(out)
    }
}

/// Stub left in context when a large tool result is externalized
/// to the token lake: head/tail excerpt + recall reference.
pub fn externalized_stub(
    reference: &str,
    tool_name: &str,
    content: &str,
    excerpt_cap: usize,
) -> String {
    format!(
        "[raxor externalized] {tool_name} result ({} chars, hash {}) stored \
         in the token lake as ref {reference} instead of held in context. \
         Retrieve excerpts with recall {{\"ref\":\"{reference}\",\"offset\":1,\
         \"limit\":200}} or search with recall {{\"query\":\"…\"}}.\n{}",
        content.chars().count(),
        content_hash(content),
        truncate_result(content.to_string(), excerpt_cap),
    )
}

/// Excerpt of externalized content: query-centred when a query
/// matches, else offset/limit lines. Pure for tests.
pub fn recall_excerpt(content: &str, query: Option<&str>, offset: usize, limit: usize) -> String {
    let lines: Vec<&str> = content.lines().collect();
    let limit = limit.clamp(1, 1000);
    if let Some(query) = query.filter(|q| !q.is_empty()) {
        let needle = query.to_lowercase();
        let hits: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter(|(_, line)| line.to_lowercase().contains(&needle))
            .map(|(i, _)| i)
            .collect();
        if hits.is_empty() {
            return format!("[raxor recall] no line matches {query:?}");
        }
        let mut out = format!(
            "[raxor recall] {} matching line(s) for {query:?}:\n",
            hits.len()
        );
        for index in hits.iter().take(limit) {
            let start = index.saturating_sub(2);
            let end = (index + 3).min(lines.len());
            for (i, line) in lines[start..end].iter().enumerate() {
                out.push_str(&format!("{}: {line}\n", start + i + 1));
            }
            out.push_str("…\n");
            if out.len() > 12_000 {
                out.push_str("[recall excerpt capped; narrow the query]\n");
                break;
            }
        }
        return out;
    }
    let start = offset.saturating_sub(1).min(lines.len());
    let end = (start + limit).min(lines.len());
    let mut out = format!(
        "[raxor recall] lines {}-{} of {}:\n",
        start + 1,
        end,
        lines.len()
    );
    for (i, line) in lines[start..end].iter().enumerate() {
        out.push_str(&format!("{}: {line}\n", start + i + 1));
    }
    out
}

/// Resolve the lake owner: explicit gate owner, else the
/// conversation row (workflow/autonomous legs).
async fn lake_owner(st: &AppState, gate: &GateContext) -> Option<String> {
    if let Some(owner) = gate.owner_id.as_ref().filter(|o| !o.is_empty()) {
        return Some(owner.clone());
    }
    let row = fetch_one(
        &st.pool,
        "SELECT created_by_key_id, owner_id FROM conversations WHERE id = ?",
        &[json!(gate.conversation_id)],
    )
    .await
    .ok()
    .flatten()?;
    row["owner_id"]
        .as_str()
        .or_else(|| row["created_by_key_id"].as_str())
        .filter(|o| !o.is_empty())
        .map(str::to_string)
}

/// Externalize a large tool result to the token lake as an
/// Artifact token (full text in payload; exports redact text
/// fields by default). Returns the lake token id as the recall
/// reference, or `None` when no owner / the put fails — the
/// caller then truncates and labels it, never inventing a ref.
async fn externalize_tool_result(
    st: &AppState,
    gate: &GateContext,
    tool_name: &str,
    content: &str,
) -> Option<String> {
    let owner = lake_owner(st, gate).await?;
    let reference = new_id();
    let view = crate::token_lake::put_token(
        st,
        &owner,
        crate::token_lake::PutRequest {
            color: "Artifact".into(),
            payload: json!({
                "artifact_id": reference,
                "kind": "other",
                "hash": content_hash(content),
                "path_ref": format!("lake://tool-result/{reference}"),
                "producer": "llm_tool_loop",
                "known_at": now_rfc3339(),
                "text": content,
                "tool": tool_name,
                "conversation_id": gate.conversation_id,
                "run_id": gate.run_id,
                "chars": content.chars().count(),
            }),
            known_at: None,
            producer: raxor_workflow::token_lake::Producer {
                kind: "api".into(),
                transition: Some("llm_tool_loop.externalize".into()),
                run_id: Some(gate.run_id.clone()),
                tier_raise_by: None,
            },
            links: Vec::new(),
            supersedes: None,
        },
    )
    .await
    .ok()?;
    view["id"].as_str().map(str::to_string)
}

/// `recall` tool execution: by lake ref, or literal search over
/// this owner's externalized tool results (newest first).
/// Sniff MIME type from magic bytes, extension as fallback.
/// Returns (mime, kind) where kind drives card rendering:
/// image | audio | video | pdf | text | archive | file.
pub fn sniff_mime(bytes: &[u8], name: &str) -> (&'static str, &'static str) {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    let magic: Option<(&str, &str)> = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(("image/png", "image"))
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some(("image/jpeg", "image"))
    } else if bytes.starts_with(b"GIF8") {
        Some(("image/gif", "image"))
    } else if bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(("image/webp", "image"))
    } else if bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        Some(("audio/wav", "audio"))
    } else if bytes.starts_with(b"ID3")
        || bytes.starts_with(b"\xff\xfb")
        || bytes.starts_with(b"\xff\xf3")
    {
        Some(("audio/mpeg", "audio"))
    } else if bytes.starts_with(b"OggS") {
        Some(if ext == "ogv" {
            ("video/ogg", "video")
        } else {
            ("audio/ogg", "audio")
        })
    } else if bytes.starts_with(b"fLaC") {
        Some(("audio/flac", "audio"))
    } else if bytes.len() > 12 && &bytes[4..8] == b"ftyp" {
        Some(if ext == "m4a" {
            ("audio/mp4", "audio")
        } else {
            ("video/mp4", "video")
        })
    } else if bytes.starts_with(b"\x1a\x45\xdf\xa3") {
        Some(("video/webm", "video"))
    } else if bytes.starts_with(b"%PDF") {
        Some(("application/pdf", "pdf"))
    } else if bytes.starts_with(b"PK\x03\x04") {
        Some(("application/zip", "archive"))
    } else if bytes.starts_with(b"\x1f\x8b") {
        Some(("application/gzip", "archive"))
    } else {
        None
    };
    if let Some(m) = magic {
        return m;
    }
    match ext.as_str() {
        "svg" => ("image/svg+xml", "image"),
        "mp3" => ("audio/mpeg", "audio"),
        "wav" => ("audio/wav", "audio"),
        "m4a" => ("audio/mp4", "audio"),
        "mp4" | "mov" => ("video/mp4", "video"),
        "webm" => ("video/webm", "video"),
        "pdf" => ("application/pdf", "pdf"),
        "zip" => ("application/zip", "archive"),
        "md" | "markdown" => ("text/markdown", "text"),
        "txt" | "log" | "csv" | "json" | "html" | "htm" => ("text/plain", "text"),
        _ => ("application/octet-stream", "file"),
    }
}

/// publish_artifact: snapshot a workspace file into the artifact
/// lake and return the card note as JSON. Bridge turns a
/// successful note into a raxor.artifact data part + CUSTOM
/// event, so the card renders inline and survives reload.
async fn tool_publish_artifact(
    st: &AppState,
    gate: &GateContext,
    root: Option<&Path>,
    args: &Value,
) -> ToolOutcome {
    let Some(root) = root else {
        return ToolOutcome::err("publish_artifact requires a bound workspace/worktree".into());
    };
    let Some(rel) = args["path"].as_str().filter(|s| !s.is_empty()) else {
        return ToolOutcome::err("publish_artifact requires path".into());
    };
    let path = match raxor_core::resolve_within(root, rel) {
        Ok(p) => p,
        Err(e) => return ToolOutcome::err(format!("publish_artifact: {e}")),
    };
    let meta = match std::fs::metadata(&path) {
        Ok(m) if m.is_file() => m,
        Ok(_) => return ToolOutcome::err("publish_artifact: not a regular file".into()),
        Err(e) => return ToolOutcome::err(format!("publish_artifact: {e}")),
    };
    if meta.len() as usize > st.cfg.max_artifact_bytes {
        return ToolOutcome::err(format!(
            "publish_artifact: {} bytes exceeds artifact cap {}",
            meta.len(),
            st.cfg.max_artifact_bytes
        ));
    }
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) => return ToolOutcome::err(format!("publish_artifact: {e}")),
    };
    let fallback = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("artifact.bin")
        .to_string();
    let name: String = args["name"]
        .as_str()
        .unwrap_or(&fallback)
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | ' '))
        .collect();
    let name = if name.trim().is_empty() {
        fallback
    } else {
        name
    };
    let (mime, kind) = sniff_mime(&bytes, &name);
    let id = new_id();
    let storage_key = format!(
        "conversations/{}/runs/{}/artifacts/{id}/{name}",
        gate.conversation_id, gate.run_id
    );
    let dest = st.cfg.lake_dir.join(&storage_key);
    if let Some(parent) = dest.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            return ToolOutcome::err(format!("publish_artifact: {e}"));
        }
    }
    if let Err(e) = std::fs::write(&dest, &bytes) {
        return ToolOutcome::err(format!("publish_artifact: {e}"));
    }
    let now = now_rfc3339();
    let title = args["title"].as_str().unwrap_or("");
    let metadata = json!({
        "source": "publish_artifact", "path": rel, "kind": kind,
        "title": title,
    });
    if let Err(e) = execute(&st.pool,
        "INSERT INTO artifacts (id,conversation_id,run_id,name,storage_key,content_hash,mime_type,byte_size,metadata_json,created_at,updated_at) VALUES (?,?,?,?,?,?,?,?,?,?,?)",
        &[json!(id), json!(gate.conversation_id), json!(gate.run_id),
          json!(name), json!(storage_key),
          json!(raxor_core::sha256_hex(&bytes)), json!(mime),
          json!(bytes.len() as i64), json!(metadata.to_string()),
          json!(now), json!(now)]).await
    {
        return ToolOutcome::err(format!("publish_artifact: {e}"));
    }
    let note = json!({
        "artifactId": id, "name": name, "path": rel,
        "byteSize": bytes.len(), "mimeType": mime, "kind": kind,
        "title": title,
    });
    ToolOutcome::ok(format!("[raxor artifact] {note}"))
}

async fn tool_recall(st: &AppState, gate: &GateContext, args: &Value) -> ToolOutcome {
    let offset = args["offset"].as_u64().unwrap_or(1).max(1) as usize;
    let limit = args["limit"].as_u64().unwrap_or(200).clamp(1, 1000) as usize;
    let query = args["query"].as_str().filter(|q| !q.trim().is_empty());
    let Some(owner) = lake_owner(st, gate).await else {
        return ToolOutcome::err(
            "recall unavailable: no owner resolved for this conversation".into(),
        );
    };
    if let Some(reference) = args["ref"].as_str().filter(|r| !r.trim().is_empty()) {
        let row = fetch_one(
            &st.pool,
            "SELECT * FROM lake_tokens WHERE id = ? AND owner_id = ? AND color = 'Artifact'",
            &[json!(reference), json!(owner)],
        )
        .await
        .ok()
        .flatten();
        let Some(row) = row else {
            return ToolOutcome::err(format!(
                "recall: no externalized result with ref {reference} for this owner"
            ));
        };
        let payload = &row["payload_json"];
        let text = payload["text"].as_str().unwrap_or("");
        return ToolOutcome::ok(format!(
            "[raxor recall ref {reference} tool={} chars={}]\n{}",
            payload["tool"].as_str().unwrap_or("tool"),
            payload["chars"].as_u64().unwrap_or(0),
            recall_excerpt(text, query, offset, limit),
        ));
    }
    let Some(query) = query else {
        return ToolOutcome::err("recall needs a ref or a query".into());
    };
    let rows = crate::db::fetch_all(
        &st.pool,
        "SELECT * FROM lake_tokens WHERE owner_id = ? AND color = 'Artifact' \
         ORDER BY created_at DESC LIMIT 200",
        &[json!(owner)],
    )
    .await
    .unwrap_or_default();
    let needle = query.to_lowercase();
    let mut out = String::new();
    let mut matched = 0usize;
    for row in &rows {
        let payload = &row["payload_json"];
        let Some(text) = payload["text"].as_str() else {
            continue;
        };
        if !text.to_lowercase().contains(&needle) {
            continue;
        }
        matched += 1;
        out.push_str(&format!(
            "[raxor recall ref {} tool={}]\n{}\n",
            row["id"].as_str().unwrap_or("?"),
            payload["tool"].as_str().unwrap_or("tool"),
            recall_excerpt(text, Some(query), offset, limit.min(50)),
        ));
        if matched >= 5 || out.len() > 12_000 {
            break;
        }
    }
    if matched == 0 {
        ToolOutcome::ok(format!(
            "[raxor recall] no externalized result matches {query:?} \
             (searched {} recent Artifact tokens)",
            rows.len()
        ))
    } else {
        ToolOutcome::ok(out)
    }
}

/// Delegate offload: bounded fresh-context sub-loop (same
/// profile/tools minus delegate recursion), summary-only return
/// so library study/search/verification does not flood the
/// parent KV cache. Sub-tool approvals still pass the durable
/// gate (conversation approvals; workflow gate events are not
/// emitted for nested calls in v1). Parent deadline/cancel bound
/// the sub-loop; its working set/external refs stay nested,
/// externalized results remain recallable by ref from the lake.
#[allow(clippy::too_many_arguments)]
async fn run_delegate(
    st: &AppState,
    cfg: &LlmConfig,
    tools_cfg: &LlmToolsConfig,
    prepared: &PreparedTools,
    gate: &GateContext,
    deadline: Instant,
    cancel: &Arc<AtomicBool>,
    delegate_index: usize,
    args: &Value,
) -> ToolOutcome {
    let Some(task) = args["task"]
        .as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    else {
        return ToolOutcome::err("delegate requires a non-empty task".into());
    };
    // RSI delegate routing: bottleneck kinds -> available ACP
    // (copilot/opencode/antigravity, UCB-ranked), media/light ->
    // local. Explicit provider/target wins except media, which
    // always stays local. ACP failure falls back to local only
    // in auto mode; explicit ACP surfaces the error.
    let task_kind = args["task_kind"]
        .as_str()
        .map(raxor_workflow::rsi::normalize_task_kind)
        .unwrap_or_else(|| raxor_workflow::rsi::classify_task_kind(task).to_string());
    let explicit_provider = args["provider"].as_str().map(str::to_string);
    let target_arg = args["target"].as_str().unwrap_or("auto");
    let started = Instant::now();
    let record_delegate_metric =
        |provider_kind: &str,
         provider_id: Option<String>,
         status: &str,
         error_class: Option<String>,
         assignment: Option<raxor_workflow::rsi::AssignmentTarget>| {
            let metric = raxor_workflow::rsi::TaskMetric {
                id: format!("delegate:{}-{}", gate.run_id, delegate_index),
                parent_task_id: Some(gate.run_id.clone()),
                conversation_id: Some(gate.conversation_id.clone()),
                handler_key: Some("delegate".into()),
                task_kind: task_kind.clone(),
                dimensions: Some(raxor_workflow::rsi::classify_dimensions(
                    task,
                    Some(&task_kind),
                    None,
                    None,
                )),
                provider_kind: provider_kind.into(),
                provider_id: provider_id
                    .clone()
                    .or_else(|| assignment.as_ref().map(|a| a.provider_id.clone())),
                model: assignment
                    .as_ref()
                    .and_then(|a| a.model.clone())
                    .or_else(|| {
                        if provider_kind == "delegate_local" {
                            Some(cfg.model.clone())
                        } else {
                            None
                        }
                    }),
                transport: assignment.as_ref().map(|a| a.transport.clone()),
                effort: assignment.as_ref().map(|a| a.effort.clone()),
                context_tokens: assignment.as_ref().and_then(|a| a.context_tokens),
                assignment_key: assignment.as_ref().map(|a| a.key()),
                status: status.into(),
                duration_ms: Some(started.elapsed().as_millis() as u64),
                errors: if status == "failed" { 1 } else { 0 },
                error_class,
                ..Default::default()
            };
            let pool = st.pool.clone();
            let owner = gate.owner_id.clone();
            async move {
                let _ = crate::telemetry::record_task_metric(&pool, owner.as_deref(), metric).await;
            }
        };
    if target_arg != "local" && !raxor_workflow::rsi::LOCAL_ONLY_KINDS.contains(&task_kind.as_str())
    {
        let available = crate::acp_proxy::available_acp_providers(st).await;
        let decision =
            crate::telemetry::routing_decision(st, task, Some(&task_kind), &available).await;
        // Explicit provider must be discovered assignable;
        // a catalog-only preset (e.g. uninstalled kilo) is
        // rejected here, never spawned on spec.
        if let Some(explicit) = &explicit_provider {
            if !available.contains(explicit) {
                return ToolOutcome::err(format!(
                    "ACP provider {explicit} is not assignable: not discovered installed+enabled+healthy (catalog-only presets become assignable only once installed); available: {available:?}"
                ));
            }
        }
        let provider = explicit_provider.clone().or_else(|| {
            if target_arg == "acp" || decision.target == "acp" {
                decision.provider_id.clone()
            } else {
                None
            }
        });
        let assignment = provider.as_ref().map(|provider| {
            decision
                .assignment
                .clone()
                .filter(|a| &a.provider_id == provider)
                .unwrap_or_else(|| {
                    raxor_workflow::rsi::AssignmentTarget::new("acp", provider, None, None, None)
                })
        });
        if let Some(provider) = provider {
            let cwd = prepared
                .root
                .as_ref()
                .map(|r| r.to_string_lossy().to_string())
                .unwrap_or_else(|| {
                    crate::config::Config::absolutize(&st.cfg.lake_dir)
                        .to_string_lossy()
                        .to_string()
                });
            let timeout = deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_secs(900));
            let acp_result = tokio::time::timeout(
                timeout,
                crate::acp_proxy::run_acp_delegate(st, &provider, task, &cwd),
            )
            .await;
            match acp_result {
                Ok(Ok(text)) => {
                    record_delegate_metric(
                        "delegate_acp",
                        Some(provider.clone()),
                        "completed",
                        None,
                        assignment.clone(),
                    )
                    .await;
                    return ToolOutcome::ok(format!(
                        "[raxor delegate via ACP {provider}: kind={task_kind}; {} | {}]\n{}",
                        decision.reason,
                        decision.evidence,
                        truncate_result(text, 8_000),
                    ));
                }
                Ok(Err(e)) => {
                    if crate::rsi::is_quota_error(&e.to_string()) {
                        crate::rsi::record_quota_cooldown(&provider, &e.to_string());
                    }
                    record_delegate_metric(
                        "delegate_acp",
                        Some(provider.clone()),
                        "failed",
                        Some("acp_delegate_failed".into()),
                        assignment.clone(),
                    )
                    .await;
                    if explicit_provider.is_some() || target_arg == "acp" {
                        return ToolOutcome::err(format!("ACP delegate {provider} failed: {e}"));
                    }
                    // auto: fall through to local with the reason
                    // visible in the local summary prefix below.
                }
                Err(_) => {
                    record_delegate_metric(
                        "delegate_acp",
                        Some(provider.clone()),
                        "failed",
                        Some("timeout".into()),
                        assignment.clone(),
                    )
                    .await;
                    if explicit_provider.is_some() || target_arg == "acp" {
                        return ToolOutcome::err(format!("ACP delegate {provider} timed out"));
                    }
                }
            }
        } else if target_arg == "acp" || explicit_provider.is_some() {
            return ToolOutcome::err(
                "no ACP provider available for delegate (CLI missing, disabled, or quota-cooled); use target=auto for local fallback"
                    .into(),
            );
        }
    }
    let max_turns = args["max_turns"].as_u64().unwrap_or(12).clamp(1, 25) as usize;
    let mut sub_cfg = tools_cfg.clone();
    sub_cfg.max_turns = max_turns;
    let sub_deadline = deadline.min(Instant::now() + Duration::from_secs(900));
    let (event_tx, mut event_rx) = mpsc::channel::<LoopEvent>(256);
    // Drain nested events (approvals are durable rows + cards;
    // nested text/tool spam must not enter the parent chat).
    let drain = tokio::spawn(async move {
        let mut notes = 0usize;
        while event_rx.recv().await.is_some() {
            notes += 1;
        }
        notes
    });
    let sub_ctx = LoopContext {
        st: st.clone(),
        cfg: cfg.clone(),
        tools_cfg: sub_cfg,
        prepared: prepared.clone_for_delegate(),
        gate: GateContext {
            owner_id: gate.owner_id.clone(),
            conversation_id: gate.conversation_id.clone(),
            run_id: format!("{}-delegate-{}", gate.run_id, delegate_index),
            workspace_id: gate.workspace_id.clone(),
            worktree_id: gate.worktree_id.clone(),
            rules: gate.rules.clone(),
            workflow: None,
        },
        deadline: sub_deadline,
        deadline_label: "delegate subagent deadline (900s cap)".into(),
        cancel: cancel.clone(),
        steer: None,
    };
    let messages = vec![
        json!({"role": "system", "content":
            "You are a bounded RAXOR delegate subagent with a fresh context. \
             Complete only the delegated task, prefer outline/digest/recall \
             over full-file reads, and return a compact summary with \
             concrete file paths, findings, changes made, and test results. \
             Do not ask the user questions."}),
        json!({"role": "user", "content": task}),
    ];
    let result = Box::pin(run_loop(sub_ctx, messages, event_tx)).await;
    let _ = drain.await;
    match result {
        Ok(outcome) => {
            record_delegate_metric(
                "delegate_local",
                Some("local".into()),
                "completed",
                None,
                Some(raxor_workflow::rsi::AssignmentTarget::new(
                    "local",
                    "local",
                    Some(cfg.model.clone()),
                    None,
                    None,
                )),
            )
            .await;
            ToolOutcome::ok(format!(
                "[raxor delegate summary (local, kind={task_kind}): {} turn(s), {} tool call(s), \
                 {} compaction(s)]\n{}",
                outcome.turns,
                outcome.tool_call_row_ids.len(),
                outcome.compactions,
                truncate_result(outcome.text, 8_000),
            ))
        }
        Err(error) => {
            record_delegate_metric(
                "delegate_local",
                Some("local".into()),
                "failed",
                Some(error.error_class().to_string()),
                Some(raxor_workflow::rsi::AssignmentTarget::new(
                    "local",
                    "local",
                    Some(cfg.model.clone()),
                    None,
                    None,
                )),
            )
            .await;
            ToolOutcome::err(format!(
                "[raxor delegate stopped: {}] {}",
                error.error_class(),
                error.message()
            ))
        }
    }
}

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
             unchanged. Always emit tool calls through the structured tool-calling \
             interface — never as text, XML tags (<function>/<parameter>), or JSON \
             in your reply; text tool calls do not execute. Never run a dev server \
             or watcher in the foreground (npm run dev, vite, uvicorn, …): use the \
             bash tool with background=true (auto-detected for known shapes); it \
             returns pid, log path and URL immediately. Check logs with tail, stop \
             with kill -- -<pid>. For existing files prefer edit (exact replace) or \
             patch (unified diff, multi-file/multi-hunk, context verified) over \
             write; reserve write for new files and full rewrites.{}",
            ctx.prepared.tool_names().join(", "),
            if ctx.tools_cfg.local_mode {
                " Local mode (memory-limit coding): reads default to \
                 400 lines plus a whole-file outline — read only the \
                 section you need by offset; grep defaults to 30 \
                 matches; re-reading an unchanged file returns a \
                 digest stub; large tool results are externalized to \
                 the token lake (recall by ref/query instead of \
                 re-running); a working-set delta (file outlines/\
                 digests) is appended as you study/change files. \
                 Offload library study/search/verification to \
                 delegate (fresh context, summary only) instead of \
                 flooding this context. After ~6 read-only calls \
                 without a write you will be nudged to start writing. \
                 Think briefly: reasoning tokens are scarce and slow \
                 on this machine — decide in a few sentences and make \
                 your first action a tool call, not a long analysis. \
                 One file per turn; finish it before studying more."
            } else {
                ""
            }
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
    // Stable-prefix discipline: system messages first, exact
    // duplicates dropped, volatile content stays at the tail.
    canonicalize_stable_prefix(&mut messages);
    // Memory-aware effective-window warning (53k/1M must not
    // look like 5% used while prefill is memory-throttled).
    if let Some(warning) = ctx.tools_cfg.effective_window_warning() {
        let _ = events
            .send(LoopEvent::Status {
                turn: 0,
                phase: "connecting",
                detail: warning,
                elapsed_secs: 0,
                estimated_input_tokens: 0,
            })
            .await;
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
    // Last turn's provider-reported input tokens + the message
    // estimate at that request: calibrates the next compaction
    // trigger with ground truth (schemas + real tokenizer).
    let mut last_input_tokens: Option<u64> = None;
    let mut last_request_message_chars = 0usize;
    let mut total_tool_calls = 0usize;
    // Loop / no-progress detection: identical tool call + identical
    // result signatures, and consecutive all-error tool turns.
    let mut call_signatures: HashMap<String, usize> = HashMap::new();
    let mut error_turn_streak = 0usize;
    // Malformed (text) tool-call recovery nudges, bounded.
    let mut malformed_nudges = 0usize;
    // Local-model harness help v1 state.
    let mut digest_cache: HashMap<String, DigestEntry> = HashMap::new();
    let mut read_streak = 0usize;
    let has_write_tools = ctx
        .prepared
        .tool_names()
        .iter()
        .any(|n| matches!(n.as_str(), "write" | "edit" | "patch"));
    let mut adaptive_lowerings = 0usize;
    let mut last_prefill_secs: Option<f64> = None;
    // Coding working set (outline+digest, external refs).
    let mut working_set = WorkingSet::default();
    let mut delegate_count = 0usize;
    // Empty/truncated final turns (no text, no tool calls, or
    // finish_reason=length): bounded continue nudges.
    let mut empty_nudges = 0usize;
    // RSI coordinator live projection (v2): every tool outcome
    // becomes an RsiEvent; verdict checked at turn boundaries.
    let mut rsi_events: Vec<raxor_workflow::rsi::RsiEvent> = Vec::new();
    let mut rsi_interventions = 0usize;
    let max_turns = ctx.tools_cfg.max_turns;
    // Steer drain at a turn boundary: append labelled user turns
    // and notify the bridge (persist + chat/Petri label).
    macro_rules! drain_steer {
        ($turn:expr) => {{
            let mut applied = 0usize;
            if let Some(inbox) = &ctx.steer {
                let drained = steer_drain(inbox);
                applied = apply_steer_messages(&mut messages, &drained);
                for msg in drained {
                    let _ = events
                        .send(LoopEvent::SteerApplied {
                            id: msg.id,
                            text: msg.text,
                            turn: $turn,
                        })
                        .await;
                }
            }
            applied
        }};
    }
    for turn in 1..=max_turns {
        if ctx.cancel.load(Ordering::SeqCst) {
            return Err(LoopError::Cancelled);
        }
        if Instant::now() >= ctx.deadline {
            return Err(LoopError::Timeout(format!(
                "Stopped before turn {turn}: timed out at the {}. Progress so \
                 far is kept — send \"continue\" to resume, or raise the limit.",
                ctx.deadline_label
            )));
        }
        // Turn boundary (previous tool results are already in
        // `messages`): inject any steering messages before the
        // next provider request. A running tool is never aborted.
        drain_steer!(turn);
        // Serverless DB signals (steer/cancel from another
        // instance): drain at turn boundary.
        {
            let signals = crate::db::fetch_all(
                &ctx.st.pool,
                "SELECT id, kind, payload_json FROM run_signals                  WHERE conversation_id=? AND consumed_at IS NULL                  ORDER BY created_at LIMIT 20",
                &[json!(ctx.gate.conversation_id.clone())],
            ).await.unwrap_or_default();
            for sig in signals {
                let _ = crate::db::execute(
                    &ctx.st.pool,
                    "UPDATE run_signals SET consumed_at=? WHERE id=?",
                    &[json!(raxor_core::now_rfc3339()), sig["id"].clone()],
                )
                .await;
                match sig["kind"].as_str() {
                    Some("steer") => {
                        if let Some(text) = sig["payload_json"]["text"].as_str() {
                            messages.push(json!({"role": "user",
                                "content": format!(
                                    "[steering message] {text}")}));
                            let _ = events
                                .send(LoopEvent::SteerApplied {
                                    id: sig["id"].as_str().unwrap_or("").to_string(),
                                    text: text.to_string(),
                                    turn,
                                })
                                .await;
                        }
                    }
                    Some("cancel") => {
                        ctx.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                    _ => {}
                }
            }
        }
        if ctx.tools_cfg.local_mode {
            digest_old_tool_call_args(&mut messages);
        }
        // Working-set delta at the tail (never the prefix):
        // what was studied/changed, outline+digest only.
        if ctx.tools_cfg.local_mode {
            if let Some(snapshot) = working_set.delta_snapshot(2_500) {
                messages.push(json!({"role": "user", "content": snapshot}));
            }
        }
        let tools = if tools_offered {
            Some(ctx.prepared.provider_tools())
        } else {
            None
        };
        let overhead_chars = tools
            .as_deref()
            .map(estimate_tool_schema_chars)
            .unwrap_or(0);
        // Actual-usage trigger: the estimate can say "fits" while
        // the provider's own count (schemas + real tokenizer, or
        // a real window smaller than configured) says otherwise.
        // Same live number the ring shows (live_context_tokens):
        // compaction fires exactly when the displayed occupancy
        // crosses the displayed trigger.
        let (live_tokens, _live_source) = live_context_tokens(
            last_input_tokens,
            last_request_message_chars,
            estimate_context_chars(&messages),
            overhead_chars,
        );
        let trigger_tokens = (ctx.tools_cfg.compaction_trigger_chars() / 4) as u64;
        let usage_force =
            (last_input_tokens.is_some() && live_tokens > trigger_tokens).then(|| {
                format!(
                    "live context {live_tokens} tokens exceeds the \
                     {trigger_tokens}-token compaction trigger"
                )
            });
        if ctx.tools_cfg.compaction_enabled
            && (usage_force.is_some()
                || estimate_context_chars(&messages) > ctx.tools_cfg.compaction_trigger_chars())
        {
            // Compaction summarizer can run silently for minutes
            // on a local model: surface it like prefill.
            let _ = events
                .send(LoopEvent::Status {
                    turn,
                    phase: "compacting",
                    detail: "Compacting context (summarizing older turns)\u{2026}".into(),
                    elapsed_secs: 0,
                    estimated_input_tokens: live_tokens as usize,
                })
                .await;
        }
        if let Some(info) = maybe_compact_structured_with(
            &ctx.cfg,
            &ctx.tools_cfg,
            &mut messages,
            ctx.deadline,
            &ctx.cancel,
            overhead_chars,
            usage_force.as_deref(),
        )
        .await
        {
            outcome.compactions += 1;
            // Compaction erased file details the digest cache
            // assumes the model still has: invalidate so the
            // next read returns full text, not a stub.
            digest_cache.clear();
            send_compaction_events(&events, &info).await;
        }
        outcome.turns = turn;
        // (usage, finish_reason, model, tool_calls) of this turn.
        type TurnDone = (
            Option<LlmUsage>,
            Option<String>,
            Option<String>,
            Vec<LlmToolCall>,
        );
        let mut turn_text = String::new();
        let mut attempt = 0usize;
        let mut overflow_retried = false;
        let mut reduced_context_retried = false;
        let mut turn_prefill_secs: Option<f64> = None;
        let mut request_message_chars: usize;
        let (usage, finish_reason, model, mut tool_calls): TurnDone = loop {
            // Every provider attempt — first turn, tool-loop turn,
            // and each retry below (transient, stall/reduced-
            // context, context-overflow), whose forced compaction
            // may have summarized the sole user turn away — must
            // carry a user query: oMLX chat templates 400 on a
            // user-less history ("No user query found in
            // messages"). Idempotent when a real user turn is
            // already present, as in a normal tool loop.
            ensure_user_query(&mut messages);
            request_message_chars = estimate_context_chars(&messages);
            let (live_tokens, live_source) = live_context_tokens(
                last_input_tokens,
                last_request_message_chars,
                request_message_chars,
                overhead_chars,
            );
            let estimated_input_tokens = live_tokens as usize;
            let _ = events
                .send(LoopEvent::Context {
                    turn,
                    tokens: live_tokens,
                    source: live_source,
                    limit_tokens: ctx.tools_cfg.effective_window_tokens(),
                    trigger_tokens: ctx.tools_cfg.compaction_trigger_chars() / 4,
                })
                .await;
            let request_started = Instant::now();
            let mut connected = false;
            let mut first_token_at: Option<Instant> = None;
            let mut last_token_at: Option<Instant> = None;
            let mut last_heartbeat =
                Instant::now() - Duration::from_secs(ctx.tools_cfg.heartbeat_secs.max(1));
            if ctx.tools_cfg.heartbeat_secs > 0 {
                let _ = events
                    .send(LoopEvent::Status {
                        turn,
                        phase: "connecting",
                        detail: format!(
                            "Sending ~{estimated_input_tokens} tokens to {}…",
                            ctx.cfg.model
                        ),
                        elapsed_secs: 0,
                        estimated_input_tokens,
                    })
                    .await;
            }
            let (mut stream_rx, handle) =
                crate::llm::stream_chat_with_tools(&ctx.cfg, messages.clone(), tools.clone())
                    .map_err(LoopError::Config)?;
            let turn_deadline =
                Instant::now() + Duration::from_secs(ctx.tools_cfg.per_turn_timeout_secs);
            let mut done: Option<TurnDone> = None;
            let mut stream_error: Option<String> = None;
            let mut stall_phase: Option<&'static str> = None;
            loop {
                tokio::select! {
                    event = stream_rx.recv() => {
                        match event {
                            Some(LlmStreamEvent::Connected) => {
                                connected = true;
                            }
                            Some(LlmStreamEvent::Reasoning(delta)) => {
                                if first_token_at.is_none() {
                                    first_token_at = Some(Instant::now());
                                    turn_prefill_secs = Some(
                                        request_started.elapsed().as_secs_f64(),
                                    );
                                }
                                last_token_at = Some(Instant::now());
                                let _ = events.send(LoopEvent::Reasoning(delta)).await;
                            }
                            Some(LlmStreamEvent::Delta(delta)) => {
                                if first_token_at.is_none() {
                                    first_token_at = Some(Instant::now());
                                    turn_prefill_secs = Some(
                                        request_started.elapsed().as_secs_f64(),
                                    );
                                }
                                last_token_at = Some(Instant::now());
                                turn_text.push_str(&delta);
                                let _ = events.send(LoopEvent::Delta(delta)).await;
                            }
                            Some(LlmStreamEvent::Done { usage, finish_reason, model, tool_calls }) => {
                                if turn_prefill_secs.is_none() {
                                    turn_prefill_secs = Some(
                                        request_started.elapsed().as_secs_f64(),
                                    );
                                }
                                done = Some((usage, finish_reason, model, tool_calls));
                                break;
                            }
                            Some(LlmStreamEvent::Error(message)) => {
                                stream_error = Some(message);
                                break;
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
                                "Stopped at turn {turn}: timed out at the {} while \
                                 waiting for the model at {}. Progress so far is kept \
                                 in this conversation — send \"continue\" to resume, \
                                 or raise the limit.",
                                ctx.deadline_label, ctx.cfg.base_url
                            )));
                        }
                        // No-token watchdog: distinguish slow KV
                        // prefill (connected, no token) from a
                        // connection hang, and from a decode stall.
                        let phase = if first_token_at.is_some() {
                            "generating"
                        } else if connected {
                            "prefill"
                        } else {
                            "connecting"
                        };
                        if ctx.tools_cfg.heartbeat_secs > 0
                            && last_heartbeat.elapsed()
                                >= Duration::from_secs(ctx.tools_cfg.heartbeat_secs)
                            && (first_token_at.is_none()
                                || last_token_at.is_some_and(|t| {
                                    t.elapsed()
                                        >= Duration::from_secs(
                                            ctx.tools_cfg.heartbeat_secs,
                                        )
                                }))
                        {
                            last_heartbeat = Instant::now();
                            let elapsed = request_started.elapsed().as_secs();
                            let detail = match phase {
                                "prefill" => format!(
                                    "Prefilling ~{estimated_input_tokens} tokens on {}… \
                                     no token yet (large KV prefill \
                                     under a memory guard can be slow)",
                                    ctx.cfg.model
                                ),
                                "generating" => format!(
                                    "Generating on {}… waiting for \
                                     the next token",
                                    ctx.cfg.model
                                ),
                                _ => format!(
                                    "Connecting to {}…",
                                    ctx.cfg.base_url
                                ),
                            };
                            let _ = events
                                .send(LoopEvent::Status {
                                    turn,
                                    phase,
                                    detail,
                                    elapsed_secs: elapsed,
                                    estimated_input_tokens,
                                })
                                .await;
                        }
                        if first_token_at.is_none()
                            && ctx.tools_cfg.prefill_watchdog_secs > 0
                            && request_started.elapsed()
                                >= Duration::from_secs(
                                    ctx.tools_cfg.prefill_watchdog_secs,
                                )
                        {
                            handle.abort();
                            stall_phase = Some(phase);
                            break;
                        }
                        if Instant::now() >= turn_deadline {
                            handle.abort();
                            stall_phase = Some(phase);
                            break;
                        }
                    }
                }
            }
            if let Some(done) = done {
                break done;
            }
            if let Some(phase) = stall_phase {
                // Stall/timeout with nothing emitted: retry once
                // with reduced context (forced compaction) before
                // giving up — large prefill under a memory guard
                // often succeeds at half the working set.
                if turn_text.is_empty()
                    && !reduced_context_retried
                    && !ctx.cancel.load(Ordering::SeqCst)
                    && Instant::now() < ctx.deadline
                {
                    reduced_context_retried = true;
                    if let Some(info) = maybe_compact_structured_with(
                        &ctx.cfg,
                        &ctx.tools_cfg,
                        &mut messages,
                        ctx.deadline,
                        &ctx.cancel,
                        overhead_chars,
                        Some("provider stall/timeout: retrying with reduced context"),
                    )
                    .await
                    {
                        outcome.compactions += 1;
                        digest_cache.clear();
                        let shrank = materially_smaller(info.before_chars, info.after_chars);
                        send_compaction_events(&events, &info).await;
                        if shrank {
                            let _ = events
                                .send(LoopEvent::Retry {
                                    turn,
                                    attempt: 1,
                                    detail: format!(
                                        "model stalled in {phase} at turn {turn} with no \
                                         token; compacted to a smaller context and \
                                         retrying the turn once"
                                    ),
                                })
                                .await;
                            continue;
                        }
                    }
                }
                let waited = if phase == "generating" {
                    format!(
                        "did not finish this turn within the per-turn timeout ({}s)",
                        ctx.tools_cfg.per_turn_timeout_secs
                    )
                } else if ctx.tools_cfg.prefill_watchdog_secs > 0 {
                    format!(
                        "produced no token within the prefill watchdog ({}s) \
                         during {phase} of ~{estimated_input_tokens} tokens — \
                         likely KV-prefill/memory pressure, not a dead server",
                        ctx.tools_cfg.prefill_watchdog_secs
                    )
                } else {
                    format!(
                        "did not finish this turn within the per-turn timeout ({}s) \
                         during {phase}",
                        ctx.tools_cfg.per_turn_timeout_secs
                    )
                };
                return Err(LoopError::Timeout(format!(
                    "Stopped at turn {turn}: the model at {} {waited}. \
                     Not retrying at ~the same size: a same-size re-prefill \
                     under a memory guard just re-throttles (retry only \
                     happens when compaction makes the request materially \
                     smaller, >=25%). Progress so far is kept — send \
                     \"continue\" to resume with a smaller working set, \
                     lower the effective window / compaction trigger, or \
                     raise per_turn_timeout_secs / prefill_watchdog_secs.",
                    ctx.cfg.base_url
                )));
            }
            let message =
                stream_error.unwrap_or_else(|| "LLM provider stream ended without a result".into());
            if message == crate::llm::TOOL_CALLS_UNSUPPORTED {
                return Err(LoopError::Unsupported(message));
            }
            // Context overflow: the provider's real window is
            // smaller than the configured one (or the estimate
            // under-counted), so pre-turn compaction never fired.
            // Force compaction to half size and retry this turn
            // once — only when nothing was emitted (no duplicate
            // visible text; tool calls are only executed from a
            // Done turn, so none can duplicate either) and only
            // when compaction actually shrank the context.
            if turn_text.is_empty()
                && !overflow_retried
                && context_overflow_provider_error(&message)
                && !ctx.cancel.load(Ordering::SeqCst)
                && Instant::now() < ctx.deadline
            {
                overflow_retried = true;
                if let Some(info) = maybe_compact_structured_with(
                    &ctx.cfg,
                    &ctx.tools_cfg,
                    &mut messages,
                    ctx.deadline,
                    &ctx.cancel,
                    overhead_chars,
                    Some("provider reported context overflow"),
                )
                .await
                {
                    outcome.compactions += 1;
                    digest_cache.clear();
                    let shrank = materially_smaller(info.before_chars, info.after_chars);
                    send_compaction_events(&events, &info).await;
                    if shrank {
                        let _ = events
                            .send(LoopEvent::Retry {
                                turn,
                                attempt: 1,
                                detail: format!(
                                    "provider context overflow at turn {turn} ({message}); \
                                     compacted and retrying the turn once"
                                ),
                            })
                            .await;
                        continue;
                    }
                }
            }
            if overflow_retried && context_overflow_provider_error(&message) {
                // Compaction did not make it materially smaller:
                // same-size retry would overflow/re-prefill again.
                return Err(LoopError::IterationCap(format!(
                    "Stopped at turn {turn}: provider context overflow \
                     ({message}) and compaction could not make the \
                     request materially smaller (>=25%), so it was not \
                     retried at ~the same size. Progress so far is \
                     kept — send \"continue\" to resume, or lower the \
                     effective window / compaction trigger on the profile."
                )));
            }
            // Retry transient failures with exponential backoff +
            // jitter, only when nothing was emitted this turn (a
            // retry can never duplicate visible text or tool calls).
            if turn_text.is_empty()
                && attempt < ctx.tools_cfg.max_retries
                && retryable_provider_error(&message)
                // Local mode: a timeout/connection retry at the
                // same large size re-prefills under the memory
                // guard; only small requests retry transiently.
                && !(ctx.tools_cfg.local_mode
                    && estimated_input_tokens
                        > ctx.tools_cfg.compaction_trigger_chars() / 4)
                && Instant::now() < ctx.deadline
            {
                attempt += 1;
                let backoff_ms =
                    500u64 * (1 << (attempt - 1)) + (turn as u64 * 37 + attempt as u64 * 91) % 250;
                let _ = events
                    .send(LoopEvent::Retry {
                        turn,
                        attempt,
                        detail: format!(
                            "provider error at turn {turn} ({message}); retrying                              attempt {attempt}/{} after {backoff_ms}ms",
                            ctx.tools_cfg.max_retries
                        ),
                    })
                    .await;
                tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                continue;
            }
            return Err(LoopError::Provider(message));
        };
        if turn_prefill_secs.is_some() {
            last_prefill_secs = turn_prefill_secs;
        }
        if ctx.tools_cfg.adaptive_context
            && adaptive_lowering_allowed_for(adaptive_lowerings, ctx.tools_cfg.local_mode)
        {
            if let Some(prefill) = turn_prefill_secs {
                let est = live_context_tokens(
                    last_input_tokens,
                    last_request_message_chars,
                    request_message_chars,
                    overhead_chars,
                )
                .0 as usize;
                if let Some(next) = adaptive_trigger_percent_floor(
                    ctx.tools_cfg.compaction_trigger_percent,
                    prefill,
                    est,
                    if ctx.tools_cfg.local_mode { 35 } else { 40 },
                ) {
                    let _ = events
                        .send(LoopEvent::Retry {
                            turn,
                            attempt: 0,
                            detail: format!(
                                "prefill took {prefill:.1}s for ~{est} tokens; \
                                 adaptive context budget lowers the compaction \
                                 trigger {}% -> {next}% for later turns \
                                 (lowering {}, floor {}%)",
                                ctx.tools_cfg.compaction_trigger_percent,
                                adaptive_lowerings + 1,
                                if ctx.tools_cfg.local_mode { 35 } else { 40 }
                            ),
                        })
                        .await;
                    ctx.tools_cfg.compaction_trigger_percent = next;
                    adaptive_lowerings += 1;
                }
            }
        }
        last_input_tokens = usage.and_then(|u| u.input_tokens);
        last_request_message_chars = request_message_chars;
        if let Some(reported) = last_input_tokens {
            let _ = events
                .send(LoopEvent::Context {
                    turn,
                    tokens: reported,
                    source: "provider_reported",
                    limit_tokens: ctx.tools_cfg.effective_window_tokens(),
                    trigger_tokens: ctx.tools_cfg.compaction_trigger_chars() / 4,
                })
                .await;
        }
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
        // Rounds separated by tool calls are separate
        // paragraphs in the accumulated text, never one
        // concatenated "...together.The missing..." block
        // (LI 2026-12-29).
        if !outcome.text.trim().is_empty()
            && !outcome.text.ends_with("\n\n")
            && !turn_text.trim().is_empty()
            && !turn_text.starts_with("\n\n")
        {
            outcome.text.push_str("\n\n");
        }
        outcome.text.push_str(&turn_text);
        // Malformed tool call as text (finish_reason=stop, no
        // structured calls): repair unambiguous shapes and run
        // them; otherwise nudge the model to re-emit structured,
        // bounded. Never exit quietly with nothing executed.
        if tool_calls.is_empty() && tools_offered && looks_like_malformed_tool_call(&turn_text) {
            match recover_malformed_tool_calls(&turn_text, &ctx.prepared.tool_names()) {
                Some(recovered) => {
                    let _ = events
                        .send(LoopEvent::Retry {
                            turn,
                            attempt: malformed_nudges + 1,
                            detail: format!(
                                "model emitted a malformed tool call as text at turn \
                                 {turn}; recovered {} structured call(s) ({}) and \
                                 executing them",
                                recovered.len(),
                                recovered
                                    .iter()
                                    .map(|c| c.name.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ),
                        })
                        .await;
                    tool_calls = recovered;
                }
                None if malformed_nudges < 2 && turn < max_turns => {
                    malformed_nudges += 1;
                    let _ = events
                        .send(LoopEvent::Retry {
                            turn,
                            attempt: malformed_nudges,
                            detail: format!(
                                "model emitted a malformed tool call as text at turn \
                                 {turn} that could not be repaired; asking it to \
                                 re-emit a structured tool call (nudge \
                                 {malformed_nudges}/2)"
                            ),
                        })
                        .await;
                    messages.push(json!({
                        "role": "assistant", "content": turn_text,
                    }));
                    messages.push(json!({
                        "role": "user",
                        "content": "[raxor] Your last reply contained a tool call \
                            written as text/XML/JSON, which does not execute. \
                            Re-emit it now using the structured tool-calling \
                            interface only (available tools: ".to_string()
                            + &ctx.prepared.tool_names().join(", ")
                            + "). Do not repeat the text form.",
                    }));
                    continue;
                }
                None => {
                    return Err(LoopError::IterationCap(format!(
                        "Stopped at turn {turn}: the model repeatedly emitted \
                         tool calls as text that could not be repaired, so \
                         nothing was executed. Send \"continue\" to resume, or \
                         try a model/profile with reliable structured tool \
                         calling."
                    )));
                }
            }
        }
        if tool_calls.is_empty() {
            // Steer that arrived during this (would-be final)
            // turn: the user is redirecting, so do not finish —
            // keep the partial answer, inject, and continue.
            if turn < max_turns && ctx.steer.as_ref().map(steer_pending).unwrap_or(0) > 0 {
                if !turn_text.trim().is_empty() {
                    messages.push(json!({
                        "role": "assistant", "content": turn_text,
                    }));
                }
                drain_steer!(turn + 1);
                continue;
            }
            // LI 2026-12-28: turn ended after slow prefill with the
            // adaptive-trigger notice as the last visible line and
            // the chat idle — the provider turn had finished with
            // no visible text and no tool calls (reasoning-only /
            // output budget consumed, finish_reason stop|length),
            // and that was returned as success: a silent stop.
            // An empty or truncated final turn is never a completed
            // answer: nudge the model to continue (bounded), else
            // stop resumably with the reason named.
            let truncated = matches!(
                outcome.finish_reason.as_deref(),
                Some("length" | "max_tokens" | "content_filter")
            );
            if turn_text.trim().is_empty() || truncated {
                let reason = outcome
                    .finish_reason
                    .clone()
                    .unwrap_or_else(|| "none reported".into());
                if empty_nudges < 2 && turn < max_turns && Instant::now() < ctx.deadline {
                    empty_nudges += 1;
                    let _ = events
                        .send(LoopEvent::Retry {
                            turn,
                            attempt: empty_nudges,
                            detail: format!(
                                "model ended turn {turn} with {} and no tool                                  call (finish_reason={reason}); asking it to                                  continue instead of stopping silently                                  (nudge {empty_nudges}/2)",
                                if turn_text.trim().is_empty() {
                                    "no visible text"
                                } else {
                                    "truncated text"
                                }
                            ),
                        })
                        .await;
                    if !turn_text.trim().is_empty() {
                        messages.push(json!({
                            "role": "assistant", "content": turn_text,
                        }));
                    }
                    messages.push(json!({
                        "role": "user",
                        "content": "[raxor] Your last turn produced no                             visible answer and no tool call, so the task                             is not finished. Continue now: either emit                             the next structured tool call or write the                             final answer. Do not repeat work already done.",
                    }));
                    continue;
                }
                return Err(LoopError::IterationCap(format!(
                    "Stopped at turn {turn}: the model repeatedly ended                      its turn with {} and no tool call                      (finish_reason={reason}), so the task did not                      finish. Progress so far is kept — send                      \"continue\" to resume, or raise max_tokens /                      lower reasoning effort on the profile.",
                    if turn_text.trim().is_empty() {
                        "no visible text"
                    } else {
                        "truncated text"
                    }
                )));
            }
            outcome.usage = aggregate_usage(&usage_turns);
            return Ok(outcome);
        }
        if turn == max_turns {
            return Err(LoopError::IterationCap(format!(
                "Stopped at the max-turns limit ({max_turns}) with the model still \
                 requesting tools ({}). The pending calls were not executed. \
                 Send \"continue\" to resume, or raise max_turns on the profile.",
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
        let mut turn_all_error = true;
        let mut loop_stop: Option<String> = None;
        let mut loop_nudge: Option<String> = None;
        for call in &tool_calls {
            total_tool_calls += 1;
            if total_tool_calls > ctx.tools_cfg.max_tool_calls {
                return Err(LoopError::IterationCap(format!(
                    "Stopped at the max tool-calls limit ({}) at {}. Send \
                     \"continue\" to resume, or raise max_tool_calls on the profile",
                    ctx.tools_cfg.max_tool_calls, call.name
                )));
            }
            let unique_id = format!("{}-t{turn}-{}", ctx.gate.run_id, call.id);
            // Malformed-quote arguments (smart/single quotes,
            // trailing commas) are repaired before giving up.
            let args_value: Value = repair_json_text(&call.arguments)
                .unwrap_or_else(|| json!({"_raw": call.arguments}));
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
                                let result = if def.name == "publish_artifact" {
                                    tool_publish_artifact(
                                        &ctx.st,
                                        &ctx.gate,
                                        ctx.prepared.root.as_deref(),
                                        &args_value,
                                    )
                                    .await
                                } else if def.name == "recall" {
                                    tool_recall(&ctx.st, &ctx.gate, &args_value).await
                                } else if def.name == "delegate" {
                                    delegate_count += 1;
                                    run_delegate(
                                        &ctx.st,
                                        &ctx.cfg,
                                        &ctx.tools_cfg,
                                        &ctx.prepared,
                                        &ctx.gate,
                                        ctx.deadline,
                                        &ctx.cancel,
                                        delegate_count,
                                        &args_value,
                                    )
                                    .await
                                } else {
                                    execute_tool(
                                        &ctx.prepared,
                                        def,
                                        &args_value,
                                        &ctx.tools_cfg,
                                        &ctx.cancel,
                                    )
                                    .await
                                };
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
                                let cap = prefill_aware_result_cap(
                                    ctx.tools_cfg.tool_result_max_chars,
                                    ctx.tools_cfg.local_mode,
                                    last_prefill_secs,
                                );
                                // Working-set observe (local coding):
                                // outline+digest per file, modified
                                // flag for writes. Content is the
                                // tool result (read) or the written
                                // text (write/edit args).
                                if ctx.tools_cfg.local_mode && !result.is_error {
                                    match def.name.as_str() {
                                        "read" => {
                                            if let Some(path) = args_value["path"].as_str() {
                                                working_set.observe_file(
                                                    path,
                                                    &result.content,
                                                    turn,
                                                    false,
                                                );
                                            }
                                        }
                                        "write" => {
                                            if let (Some(path), Some(body)) = (
                                                args_value["path"].as_str(),
                                                args_value["content"].as_str(),
                                            ) {
                                                working_set.observe_file(path, body, turn, true);
                                            }
                                        }
                                        "edit" => {
                                            if let Some(path) = args_value["path"].as_str() {
                                                working_set.observe_file(
                                                    path,
                                                    &result.content,
                                                    turn,
                                                    true,
                                                );
                                            }
                                        }
                                        "patch" => {
                                            for path in patch_target_paths(&args_value) {
                                                working_set.observe_file(
                                                    &path,
                                                    &result.content,
                                                    turn,
                                                    true,
                                                );
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                                // Digest cache (local mode, readonly
                                // success, recall excluded): identical
                                // re-read returns summary stub.
                                let readonly_call = def.effect == EffectClass::ReadOnly
                                    || (def.name == "bash"
                                        && args_value["command"]
                                            .as_str()
                                            .is_some_and(bash_is_readonly));
                                let digest_content = if ctx.tools_cfg.local_mode
                                    && !result.is_error
                                    && readonly_call
                                    && def.name != "recall"
                                {
                                    let key = format!("{}|{}", call.name, args_value);
                                    let (content, entry) = digest_apply(
                                        digest_cache.get(&key),
                                        result.content.clone(),
                                        turn,
                                    );
                                    let stub = content.starts_with("[raxor digest] unchanged")
                                        || (content.starts_with("[raxor digest] changed")
                                            && content.chars().count() <= cap);
                                    digest_cache.insert(key, entry);
                                    stub.then_some(content)
                                } else {
                                    None
                                };
                                let content = if let Some(stub) = digest_content {
                                    stub
                                } else if ctx.tools_cfg.local_mode
                                    && !result.is_error
                                    && def.name != "recall"
                                    && result.content.chars().count() > cap
                                {
                                    // Externalize large results to
                                    // the token lake; context keeps
                                    // excerpt + recall ref only.
                                    match externalize_tool_result(
                                        &ctx.st,
                                        &ctx.gate,
                                        &def.name,
                                        &result.content,
                                    )
                                    .await
                                    {
                                        Some(reference) => {
                                            working_set.observe_ref(&reference);
                                            externalized_stub(
                                                &reference,
                                                &def.name,
                                                &result.content,
                                                cap / 2,
                                            )
                                        }
                                        None => format!(
                                            "[raxor externalize failed: no lake \
                                             owner/put failed; truncated only]\n{}",
                                            truncate_result(result.content.clone(), cap)
                                        ),
                                    }
                                } else {
                                    truncate_result(result.content.clone(), cap)
                                };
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
            {
                use raxor_workflow::rsi::RsiEvent;
                if is_error {
                    rsi_events.push(RsiEvent::ToolError {
                        name: call.name.clone(),
                        error: content.clone(),
                    });
                } else {
                    if matches!(
                        call.name.as_str(),
                        "write" | "edit" | "patch" | "publish_artifact"
                    ) {
                        rsi_events.push(RsiEvent::FileChange {
                            path: call.name.clone(),
                        });
                    }
                    rsi_events.push(RsiEvent::ToolCall {
                        name: call.name.clone(),
                    });
                }
            }
            outcome.tool_records.push(json!({
                "name": call.name,
                "external_call_id": call.id,
                "is_error": is_error,
                "approval_id": approval_id,
            }));
            if !is_error {
                turn_all_error = false;
            }
            let signature = format!(
                "{}|{}|{}|{}",
                call.name,
                call.arguments,
                content.len(),
                content.chars().take(200).collect::<String>()
            );
            let count = {
                let entry = call_signatures.entry(signature).or_insert(0);
                *entry += 1;
                *entry
            };
            if count == 3 {
                loop_nudge = Some(format!(
                    "[raxor loop detection] The identical {} call has returned the \
                     identical result 3 times. Do not repeat it unchanged: change \
                     approach, use different arguments, or answer with what you have.",
                    call.name
                ));
            }
            // Repeated-read streak: nudge to write/answer.
            let streak_readonly =
                matches!(def.as_ref().map(|d| d.effect), Some(EffectClass::ReadOnly))
                    || (call.name == "bash"
                        && serde_json::from_str::<Value>(&call.arguments)
                            .ok()
                            .and_then(|a| a["command"].as_str().map(str::to_string))
                            .is_some_and(|c| bash_is_readonly(&c)));
            match streak_readonly.then_some(EffectClass::ReadOnly) {
                Some(EffectClass::ReadOnly) => {
                    read_streak += 1;
                    if loop_nudge.is_none() {
                        loop_nudge = read_streak_nudge(
                            read_streak,
                            has_write_tools,
                            ctx.tools_cfg.local_mode,
                        );
                    }
                }
                _ => read_streak = 0,
            }
            if count >= 5 {
                loop_stop = Some(format!(
                    "Stopped: loop detected — the identical {} call returned the \
                     identical result {count} times with no progress. Progress is \
                     kept; send \"continue\" with guidance to resume differently.",
                    call.name
                ));
            }
            messages.push(json!({
                "role": "tool",
                "tool_call_id": call.id,
                "name": call.name,
                "content": content,
            }));
        }
        if let Some(stop) = loop_stop {
            return Err(LoopError::IterationCap(stop));
        }
        if turn_all_error {
            error_turn_streak += 1;
        } else {
            error_turn_streak = 0;
        }
        if error_turn_streak == 3 && loop_nudge.is_none() {
            loop_nudge = Some(
                "[raxor no-progress detection] The last 3 tool turns all returned \
                 errors. Stop and reassess: inspect the errors, change approach, \
                 or explain the blocker instead of retrying unchanged."
                    .into(),
            );
        }
        if error_turn_streak >= 5 {
            return Err(LoopError::IterationCap(
                "Stopped: no progress — 5 consecutive tool turns returned only \
                 errors. Progress is kept; send \"continue\" with guidance to \
                 resume differently."
                    .into(),
            ));
        }
        // RSI live verdict: analyze at every turn boundary once
        // enough events exist. Bounded interventions: ledger
        // steer twice, then stop the run with the ledger so a
        // stronger profile / user guidance can take over.
        if rsi_events.len() >= 6 {
            let analysis = raxor_workflow::rsi::analyze(&rsi_events);
            if analysis.is_stalled() {
                rsi_interventions += 1;
                let detail = format!(
                    "RSI coordinator: stall detected mid-run. {}",
                    analysis.ledger
                );
                let _ = events
                    .send(LoopEvent::RsiNotice {
                        detail: detail.clone(),
                    })
                    .await;
                if rsi_interventions >= 3 {
                    return Err(LoopError::IterationCap(format!(
                        "Stopped by RSI coordinator after repeated                          stall interventions. {detail} Progress is                          kept; send \"continue\" (Auto will                          escalate) or switch profile.")));
                }
                messages.push(json!({"role": "system", "content":
                    format!("[raxor RSI coordinator] {detail}                         Your current hypothesis is likely refuted.                         Stop repeating clustered actions. State a                         new hypothesis, design a discriminating                         test whose outcome differs between rival                         hypotheses, run it, and only then fix.")}));
                // Reset window so the next verdict measures the
                // response to the intervention, not old history.
                rsi_events.clear();
            }
        }
        if let Some(nudge) = loop_nudge {
            messages.push(json!({"role": "system", "content": nudge}));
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
            // recall/delegate are executed by the loop itself
            // (lake / sub-loop); reaching here is a wiring error.
            if matches!(name.as_str(), "recall" | "delegate" | "publish_artifact") {
                return ToolOutcome::err(format!(
                    "{name} is executed by the tool loop, not execute_tool"
                ));
            }
            // Serverless: bash runs in Vercel Sandbox, no
            // local workspace root required.
            if name == "bash" && crate::vercel_sandbox::enabled() {
                let command = args["command"].as_str().unwrap_or("");
                let conv =
                    std::env::var("RAXOR_SANDBOX_NAME").unwrap_or_else(|_| "serverless".into());
                return match crate::vercel_sandbox::bash(&conv, command).await {
                    Ok(out) => ToolOutcome::ok(format!(
                        "{}{}",
                        out["stdout"].as_str().unwrap_or(""),
                        out["stderr"].as_str().unwrap_or("")
                    )),
                    Err(e) => ToolOutcome::err(format!("vercel sandbox bash failed: {e}")),
                };
            }
            let Some(root) = &prepared.root else {
                return ToolOutcome::err("builtin tools require a bound workspace/worktree".into());
            };
            match name.as_str() {
                "read" => tool_read(root, args, cfg.local_mode),
                "write" => tool_write(root, args),
                "edit" => tool_edit(root, args),
                "patch" => tool_patch(root, args),
                "grep" => tool_grep(root, args, cancel, cfg.local_mode),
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
    fn malformed_tool_call_shapes_recovered_or_rejected() {
        let avail: Vec<String> = ["read", "write", "bash"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        // <function=name> with parameters; bash timeout -> timeout_ms.
        let calls = recover_malformed_tool_calls(
            "<function=bash><parameter=command>mkdir -p x</parameter>\
             <parameter=timeout>100000</parameter></function></tool_call>",
            &avail,
        )
        .unwrap();
        assert_eq!(calls[0].name, "bash");
        let args: Value = serde_json::from_str(&calls[0].arguments).unwrap();
        assert_eq!(args["command"], json!("mkdir -p x"));
        assert_eq!(args["timeout_ms"], json!(100000));
        // LI's orphan-tag + command-JSON shape.
        let calls = recover_malformed_tool_calls(
            "Let me write files. </parameter> <parameter=timeout> 100000 \
             </parameter> </function> </tool_call>\n{\"command\": \"cd x && \
             mkdir -p src\"}",
            &avail,
        )
        .unwrap();
        assert_eq!(calls[0].name, "bash");
        let args: Value = serde_json::from_str(&calls[0].arguments).unwrap();
        assert_eq!(args["timeout_ms"], json!(100000));
        // <invoke> + JSON name/arguments shapes.
        let calls = recover_malformed_tool_calls(
            "<invoke name=\"read\"><parameter name=\"path\">a.txt</parameter></invoke>",
            &avail,
        )
        .unwrap();
        assert_eq!(calls[0].name, "read");
        let calls = recover_malformed_tool_calls(
            "<tool_call>{\"name\": \"write\", \"arguments\": \
             {\"path\": \"a.txt\", \"content\": \"hi\"}}</tool_call>",
            &avail,
        )
        .unwrap();
        assert_eq!(calls[0].name, "write");
        // Unknown tool / plain prose: not recovered (caller nudges
        // only when markup is present; prose never triggers).
        assert!(recover_malformed_tool_calls(
            "<function=fly><parameter=x>1</parameter></function>",
            &avail,
        )
        .is_none());
        assert!(!looks_like_malformed_tool_call(
            "I will write the files in batches now."
        ));
        assert!(looks_like_malformed_tool_call("done </parameter>"));
        // patch recovery: apply_patch alias, bare {"patch": ...},
        // orphan patch parameter. Diff stays a raw string.
        let avail: Vec<String> = ["read", "patch", "bash"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let diff = "--- a/x.txt\n+++ b/x.txt\n@@ -1 +1 @@\n-old\n+new";
        let calls = recover_malformed_tool_calls(
            &format!("<function=apply_patch><parameter=diff>{diff}</parameter></function>"),
            &avail,
        )
        .unwrap();
        assert_eq!(calls[0].name, "patch");
        let args: Value = serde_json::from_str(&calls[0].arguments).unwrap();
        assert_eq!(args["patch"], json!(diff));
        let calls =
            recover_malformed_tool_calls(&json!({"patch": diff}).to_string(), &avail).unwrap();
        assert_eq!(calls[0].name, "patch");
        let calls = recover_malformed_tool_calls(
            &format!("</parameter> <parameter=patch>{diff}</parameter>"),
            &avail,
        )
        .unwrap();
        assert_eq!(calls[0].name, "patch");
    }

    #[test]
    fn tools_config_defaults_and_validation() {
        let cfg = parse_tools_config(None).unwrap();
        assert!(cfg.enabled);
        assert_eq!(cfg.builtin.len(), 10);
        assert_eq!(cfg.max_turns, 60);
        assert_eq!(cfg.execution_deadline_secs, 1800);
        assert_eq!(cfg.per_turn_timeout_secs, 600);
        assert_eq!(cfg.compaction_trigger_chars(), 191_692);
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
        let cfg = parse_tools_config(Some(&json!({"builtin": ["patch", "read"]}))).unwrap();
        assert_eq!(cfg.builtin, ["patch", "read"]);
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
    fn ensure_user_query_inserts_continue_turn_when_no_user() {
        let roles: for<'a> fn(&'a [Value]) -> Vec<&'a str> = |messages| {
            messages
                .iter()
                .map(|m| m["role"].as_str().unwrap_or("?"))
                .collect()
        };
        let tool_pair = |id: &str| {
            vec![
                json!({"role": "assistant", "content": null,
                    "tool_calls": [{"id": id, "type": "function",
                        "function": {"name": "read", "arguments": "{}"}}]}),
                json!({"role": "tool", "tool_call_id": id,
                    "name": "read", "content": "result"}),
            ]
        };

        // Empty history and system-only history.
        let mut messages: Vec<Value> = Vec::new();
        assert!(ensure_user_query(&mut messages));
        assert_eq!(roles(&messages), ["user"]);
        assert_eq!(messages[0]["content"], SYNTHETIC_CONTINUE_USER_MESSAGE);
        let mut messages = vec![json!({"role": "system", "content": "sys"})];
        assert!(ensure_user_query(&mut messages));
        assert_eq!(roles(&messages), ["system", "user"]);

        // Post-compaction shape: system + summary system +
        // assistant/tool tail, sole user turn summarized away.
        // Synthetic turn lands after the system prefix, before
        // the tail, pairing intact; a second call is a no-op.
        let mut messages = vec![
            json!({"role": "system", "content": "sys"}),
            json!({"role": "system", "content": "[raxor compaction: summary]"}),
        ];
        messages.extend(tool_pair("c1"));
        messages.extend(tool_pair("c2"));
        assert!(ensure_user_query(&mut messages));
        assert_eq!(
            roles(&messages),
            [
                "system",
                "system",
                "user",
                "assistant",
                "tool",
                "assistant",
                "tool"
            ]
        );
        assert_eq!(messages[2]["content"], SYNTHETIC_CONTINUE_USER_MESSAGE);
        assert!(!ensure_user_query(&mut messages));
        assert_eq!(messages.iter().filter(|m| m["role"] == "user").count(), 1);

        // Tool-only history with no system prefix.
        let mut messages = tool_pair("c1");
        assert!(ensure_user_query(&mut messages));
        assert_eq!(roles(&messages), ["user", "assistant", "tool"]);

        // Normal tool loop: real user turn earlier, tail is
        // assistant/tool only — untouched, no synthetic turn.
        let mut messages = vec![
            json!({"role": "system", "content": "sys"}),
            json!({"role": "user", "content": "build it"}),
        ];
        messages.extend(tool_pair("c1"));
        let before = messages.clone();
        assert!(!ensure_user_query(&mut messages));
        assert_eq!(messages, before);
        // Content-parts user turn counts as a query too.
        let mut messages = vec![json!({"role": "user", "content": [
            {"type": "text", "text": "build it"}]})];
        assert!(!ensure_user_query(&mut messages));

        // Empty last user turn is filled in place (templates that
        // pick the last user query would find nothing), whether
        // or not an earlier valid user turn exists.
        let mut messages = vec![
            json!({"role": "system", "content": "sys"}),
            json!({"role": "user", "content": "  "}),
        ];
        messages.extend(tool_pair("c1"));
        assert!(ensure_user_query(&mut messages));
        assert_eq!(roles(&messages), ["system", "user", "assistant", "tool"]);
        assert_eq!(messages[1]["content"], SYNTHETIC_CONTINUE_USER_MESSAGE);
        let mut messages = vec![
            json!({"role": "user", "content": "build it"}),
            json!({"role": "assistant", "content": "done"}),
            json!({"role": "user", "content": null}),
        ];
        assert!(ensure_user_query(&mut messages));
        assert_eq!(messages[0]["content"], "build it");
        assert_eq!(messages[2]["content"], SYNTHETIC_CONTINUE_USER_MESSAGE);
    }

    #[test]
    fn deterministic_compaction_dropping_sole_user_restores_user_query() {
        // Sole user turn first, then a long assistant/tool tail:
        // dropping oldest groups to fit the budget removes the
        // user turn, and the compacted history must still carry
        // a (synthetic) user query for the next provider request.
        let mut messages = vec![
            json!({"role": "system", "content": "sys"}),
            json!({"role": "user", "content": "original objective"}),
        ];
        for i in 0..10 {
            messages.push(json!({"role": "assistant", "content": null,
                "tool_calls": [{"id": format!("c{i}"), "type": "function",
                    "function": {"name": "read", "arguments": "{}"}}]}));
            messages.push(json!({"role": "tool", "tool_call_id": format!("c{i}"),
                "name": "read", "content": "x".repeat(2000)}));
        }
        let detail = compact_messages(&mut messages, 1500).expect("compaction happened");
        assert!(detail.contains("dropped"), "{detail}");
        assert!(
            !messages
                .iter()
                .any(|m| m["content"].as_str() == Some("original objective")),
            "sole user turn was dropped: {messages:?}"
        );
        let users: Vec<&Value> = messages.iter().filter(|m| m["role"] == "user").collect();
        assert_eq!(users.len(), 1, "{messages:?}");
        assert_eq!(users[0]["content"], SYNTHETIC_CONTINUE_USER_MESSAGE);
        // Synthetic turn sits after the system prefix (incl. the
        // dropped-messages summary), before the retained tail.
        let user_at = messages.iter().position(|m| m["role"] == "user").unwrap();
        assert!(messages[..user_at].iter().all(|m| m["role"] == "system"));
        assert_eq!(messages[user_at + 1]["role"], "assistant");
    }

    #[test]
    fn summarizer_messages_always_carry_a_user_query() {
        // Tool-only head being summarized: the summarizer request
        // itself must still have a user turn, with the transcript
        // embedded in it.
        let head = vec![
            json!({"role": "assistant", "content": null, "tool_calls": [
                {"id": "c1", "type": "function", "function":
                    {"name": "read", "arguments": "{\"path\":\"src/x.rs\"}"}}]}),
            json!({"role": "tool", "name": "read", "content": "file body"}),
        ];
        let messages = summarizer_messages(&LlmToolsConfig::default(), &head);
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[1]["role"], "user");
        let prompt = messages[1]["content"].as_str().unwrap();
        assert!(
            prompt.contains("Summarize the conversation transcript"),
            "{prompt}"
        );
        assert!(prompt.contains("file body"), "{prompt}");
        assert!(user_message_has_query(&messages[1]));
    }

    #[tokio::test]
    async fn structured_compaction_of_tool_only_tail_keeps_user_query() {
        // Sole user turn + long tool tail, forced compaction
        // (overflow-retry shape): the retained tail is
        // assistant/tool only, so the compacted history handed
        // to the retry must gain a synthetic continue user turn
        // after the summary system message. Deadline already
        // passed: deterministic fallback, no provider call.
        let cfg = LlmConfig {
            preset: None,
            base_url: "http://127.0.0.1:1/v1".into(),
            model: "m".into(),
            api_key_secret_ref: None,
            temperature: None,
            max_tokens: None,
            headers: vec![],
        };
        let cancel = AtomicBool::new(false);
        let mut messages = vec![
            json!({"role": "system", "content": "sys"}),
            json!({"role": "user", "content": "original objective"}),
        ];
        for i in 0..10 {
            messages.push(json!({"role": "assistant", "content": null,
                "tool_calls": [{"id": format!("c{i}"), "type": "function",
                    "function": {"name": "read", "arguments": "{}"}}]}));
            messages.push(json!({"role": "tool", "tool_call_id": format!("c{i}"),
                "name": "read", "content": "x".repeat(2000)}));
        }
        let info = maybe_compact_structured_with(
            &cfg,
            &LlmToolsConfig::default(),
            &mut messages,
            Instant::now(),
            &cancel,
            0,
            Some("provider reported context overflow"),
        )
        .await
        .expect("forced compaction fires");
        assert_eq!(info.method, "deterministic_fallback");
        assert!(
            info.summary.contains("original objective"),
            "{}",
            info.summary
        );
        let roles: Vec<&str> = messages
            .iter()
            .map(|m| m["role"].as_str().unwrap_or("?"))
            .collect();
        // First user objective preserved verbatim after the
        // system prefix, then the compaction summary system
        // message, then the retained tail — no synthetic
        // continue turn needed (real user query present).
        assert_eq!(
            roles,
            [
                "system",
                "user",
                "system",
                "assistant",
                "tool",
                "assistant",
                "tool",
                "assistant",
                "tool"
            ]
        );
        assert_eq!(messages[1]["content"], "original objective");
        assert!(
            messages[2]["content"]
                .as_str()
                .unwrap()
                .contains("[raxor compaction"),
            "{}",
            messages[2]
        );
        // Idempotent for the retry attempt that follows.
        assert!(!ensure_user_query(&mut messages));
    }

    #[test]
    fn structured_summary_validation_and_deterministic_fallback() {
        let head = vec![
            json!({"role": "user", "content": "build the dashboard"}),
            json!({"role": "assistant", "content": null, "tool_calls": [
                {"id": "c1", "type": "function", "function":
                    {"name": "read", "arguments": "{\"path\":\"src/types.ts\"}"}}]}),
            json!({"role": "tool", "name": "read",
                   "content": "error: file locked"}),
        ];
        let summary = deterministic_structured_summary(&head);
        assert!(structured_summary_valid(&summary), "{summary}");
        for heading in COMPACTION_HEADINGS {
            assert!(summary.contains(heading), "missing {heading}");
        }
        assert!(summary.contains("build the dashboard"));
        assert!(summary.contains("src/types.ts"));
        assert!(summary.contains("file locked"));
        assert!(!structured_summary_valid(
            "just a paragraph of prose ".repeat(10).as_str()
        ));
        // Config: trigger math + explicit budget cap + validation.
        let cfg = parse_tools_config(Some(&json!({
            "context_window_tokens": 10000, "compaction_trigger_percent": 80,
        })))
        .unwrap();
        assert_eq!(cfg.compaction_trigger_chars(), 18_892);
        let cfg = parse_tools_config(Some(&json!({
            "context_window_tokens": 10000, "context_budget_chars": 6000,
        })))
        .unwrap();
        assert_eq!(cfg.compaction_trigger_chars(), 6_000);
        assert!(parse_tools_config(Some(&json!({"compaction_trigger_percent": 99}))).is_err());
        assert!(parse_tools_config(Some(&json!({"per_turn_timeout_secs": 0}))).is_err());
    }

    #[test]
    fn context_overflow_detection_and_usage_projection() {
        for msg in [
            "LLM provider returned HTTP 400: request rejected [code=context_length_exceeded]",
            "This model's maximum context length is 8192 tokens",
            "prompt is too long: 9000 tokens > 8192",
            "input too long for the context window",
            "too many tokens in request",
        ] {
            assert!(context_overflow_provider_error(msg), "{msg}");
        }
        for msg in [
            "LLM provider returned HTTP 401: invalid api key",
            "rate limit exceeded, retry later",
            "connection refused",
            "tool returned an error about context",
        ] {
            assert!(!context_overflow_provider_error(msg), "{msg}");
        }
        // Projection: growth adds, compaction shrink subtracts.
        assert_eq!(projected_input_tokens(1_000, 4_000, 8_000), 2_000);
        assert_eq!(projected_input_tokens(1_000, 8_000, 4_000), 0);
        // Live ring number: provider projection once reported
        // (tool-result delta included), schema-inclusive estimate
        // before that — never thread-text-only.
        assert_eq!(
            live_context_tokens(Some(9_435), 20_000, 24_000, 8_000),
            (10_435, "provider_projected")
        );
        assert_eq!(
            live_context_tokens(None, 0, 20_000, 8_000),
            (7_000, "estimate_incl_schemas")
        );
        assert_eq!(projected_input_tokens(1_000, 4_000, 4_000), 1_000);
    }

    #[test]
    fn local_preset_defaults_and_adaptive_trigger() {
        // oMLX preset: robustness defaults for unset knobs only.
        let cfg = tools_config_from_profile(&json!({
            "llm_preset": "omlx", "llm_tools_json": {}
        }))
        .unwrap();
        assert!(cfg.local_mode);
        assert_eq!(cfg.compaction_trigger_percent, 50);
        assert_eq!(cfg.tool_result_max_chars, 12_000);
        assert_eq!(cfg.output_reserve_tokens, 2_048);
        assert_eq!(cfg.prefill_watchdog_secs, 240);
        assert_eq!(cfg.heartbeat_secs, 10);
        // Explicit values win over local defaults.
        let cfg = tools_config_from_profile(&json!({
            "llm_preset": "omlx",
            "llm_tools_json": {"compaction_trigger_percent": 80,
                               "prefill_watchdog_secs": 0}
        }))
        .unwrap();
        assert_eq!(cfg.compaction_trigger_percent, 80);
        assert_eq!(cfg.prefill_watchdog_secs, 0);
        // Generic preset keeps the hosted defaults.
        let cfg = tools_config_from_profile(&json!({
            "llm_preset": "generic", "llm_tools_json": {}
        }))
        .unwrap();
        assert!(!cfg.local_mode);
        assert_eq!(cfg.compaction_trigger_percent, 80);
        assert_eq!(cfg.prefill_watchdog_secs, 0);
        // Adaptive budget: slow prefill lowers, floor 40.
        assert_eq!(adaptive_trigger_percent(60, 31.0, 4_000), Some(50));
        assert_eq!(adaptive_trigger_percent(60, 16.0, 20_000), Some(50));
        assert_eq!(adaptive_trigger_percent(60, 9.0, 40_000), Some(50));
        assert_eq!(adaptive_trigger_percent(60, 2.0, 40_000), None);
        assert_eq!(adaptive_trigger_percent(40, 60.0, 40_000), None);
    }

    #[test]
    fn summarizer_transcript_cap_scales_with_window() {
        let cap = |window: usize| {
            parse_tools_config(Some(&json!({"context_window_tokens": window})))
                .unwrap()
                .summarizer_transcript_cap_chars()
        };
        assert_eq!(cap(4_000), 4_000); // floor
        assert_eq!(cap(16_000), 23_808); // half the usable window, ~4 chars/token
        assert_eq!(cap(64_000), 100_000); // historical ceiling preserved
        assert_eq!(
            LlmToolsConfig::default().summarizer_transcript_cap_chars(),
            100_000
        );
        // Rendered transcript respects a small cap (label included).
        let head: Vec<Value> = (0..20)
            .map(|i| json!({"role": "user", "content": format!("m{i} {}", "x".repeat(2_000))}))
            .collect();
        let rendered = render_transcript(&head, 4_000);
        assert!(rendered.len() <= 4_000, "{}", rendered.len());
        assert!(rendered.contains("[transcript truncated for summarizer]"));
    }

    #[tokio::test]
    async fn forced_compaction_below_trigger_and_tool_schema_overhead() {
        let cfg = LlmConfig {
            preset: None,
            base_url: "http://127.0.0.1:1/v1".into(),
            model: "m".into(),
            api_key_secret_ref: None,
            temperature: None,
            max_tokens: None,
            headers: vec![],
        };
        let cancel = AtomicBool::new(false);
        let history = |pairs: usize, chars: usize| {
            let mut messages = vec![json!({"role": "system", "content": "sys"})];
            for i in 0..pairs {
                messages.push(json!({"role": "user",
                    "content": format!("q{i} {}", "x".repeat(chars))}));
                messages.push(json!({"role": "assistant",
                    "content": format!("a{i} {}", "y".repeat(chars))}));
            }
            messages
        };
        // Forced (provider overflow) well below the default trigger:
        // deadline already passed, so the deterministic fallback is
        // used and no provider call is made.
        let tools_cfg = LlmToolsConfig::default();
        let mut messages = history(10, 2_000);
        let before = estimate_context_chars(&messages);
        assert!(before < tools_cfg.compaction_trigger_chars());
        let info = maybe_compact_structured_with(
            &cfg,
            &tools_cfg,
            &mut messages,
            Instant::now(),
            &cancel,
            0,
            Some("provider reported context overflow"),
        )
        .await
        .expect("forced compaction fires below the trigger");
        assert_eq!(info.method, "deterministic_fallback");
        assert!(info.detail.contains("forced compaction"), "{}", info.detail);
        assert!(
            info.after_chars < before / 2 + 2_000,
            "{} -> {}",
            before,
            info.after_chars
        );
        assert!(structured_summary_valid(&info.summary));
        // Tool-schema overhead: messages alone fit the trigger,
        // messages + schemas do not.
        let tools_cfg = parse_tools_config(Some(&json!({
            "context_window_tokens": 10000, "compaction_trigger_percent": 80,
        })))
        .unwrap();
        assert_eq!(tools_cfg.compaction_trigger_chars(), 18_892);
        let mut messages = history(4, 2_000); // ~16k chars of messages
        let tools = vec![json!({"type": "function", "function": {
            "name": "big", "description": "d".repeat(4_000),
            "parameters": {"type": "object"}}})];
        assert!(estimate_context_chars(&messages) <= 18_892);
        assert!(estimate_request_chars(&messages, Some(&tools)) > 18_892);
        assert!(
            maybe_compact_structured(&cfg, &tools_cfg, &mut messages, Instant::now(), &cancel,)
                .await
                .is_none()
        );
        let info = maybe_compact_structured_with(
            &cfg,
            &tools_cfg,
            &mut messages,
            Instant::now(),
            &cancel,
            estimate_tool_schema_chars(&tools),
            None,
        )
        .await
        .expect("schema overhead pushes the estimate over the trigger");
        assert!(info.after_chars < info.before_chars);
    }

    #[test]
    fn builtin_containment_and_edit() {
        let dir = std::env::temp_dir().join(format!("raxor-llm-tools-{}", new_id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/a.txt"), "hello\nworld\n").unwrap();
        let root = std::fs::canonicalize(&dir).unwrap();
        let cancel = AtomicBool::new(false);
        assert!(!tool_read(&root, &json!({"path": "src/a.txt"}), false).is_error);
        assert!(tool_read(&root, &json!({"path": "../escape"}), false).is_error);
        assert!(tool_read(&root, &json!({"path": "/etc/passwd"}), false).is_error);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc", root.join("link")).unwrap();
            assert!(tool_read(&root, &json!({"path": "link/passwd"}), false).is_error);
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
        let grep = tool_grep(&root, &json!({"pattern": "raxor"}), &cancel, false);
        assert!(grep.content.contains("src/a.txt:2"), "{}", grep.content);
        let glob = tool_glob(&root, &json!({"pattern": "**/*.txt"}), &cancel);
        assert!(glob.content.contains("src/a.txt"), "{}", glob.content);
        std::fs::remove_dir_all(&dir).ok();
    }
    #[test]
    fn patch_apply_multi_file_multi_hunk_create_delete() {
        let dir = std::env::temp_dir().join(format!("raxor-patch-test-{}", new_id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/a.txt"), "one\ntwo\nthree\nfour\nfive\n").unwrap();
        std::fs::write(dir.join("src/gone.txt"), "bye\n").unwrap();
        let root = std::fs::canonicalize(&dir).unwrap();
        let diff = "\
diff --git a/src/a.txt b/src/a.txt
--- a/src/a.txt
+++ b/src/a.txt
@@ -1,3 +1,3 @@
 one
-two
+TWO
 three
@@ -4,2 +4,3 @@
 four
+four-and-a-half
 five
--- /dev/null
+++ b/src/new.txt
@@ -0,0 +1,2 @@
+fresh
+file
--- a/src/gone.txt
+++ /dev/null
@@ -1 +0,0 @@
-bye
";
        let out = tool_patch(&root, &json!({"patch": diff}));
        assert!(!out.is_error, "{}", out.content);
        assert!(
            out.content.contains("patched src/a.txt (2 hunks)"),
            "{}",
            out.content
        );
        assert!(
            out.content.contains("created src/new.txt"),
            "{}",
            out.content
        );
        assert!(
            out.content.contains("deleted src/gone.txt"),
            "{}",
            out.content
        );
        assert_eq!(
            std::fs::read_to_string(root.join("src/a.txt")).unwrap(),
            "one\nTWO\nthree\nfour\nfour-and-a-half\nfive\n"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("src/new.txt")).unwrap(),
            "fresh\nfile\n"
        );
        assert!(!root.join("src/gone.txt").exists());
        // Line drift: stated line wrong, context unique -> applies.
        let drift = "\
--- a/src/a.txt
+++ b/src/a.txt
@@ -40,3 +40,3 @@
 three
-four
+FOUR
 four-and-a-half
";
        let out = tool_patch(&root, &json!({"patch": drift}));
        assert!(!out.is_error, "{}", out.content);
        assert!(std::fs::read_to_string(root.join("src/a.txt"))
            .unwrap()
            .contains("FOUR"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn patch_context_mismatch_is_atomic_and_contained() {
        let dir = std::env::temp_dir().join(format!("raxor-patch-test-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "alpha\nbeta\n").unwrap();
        std::fs::write(dir.join("b.txt"), "gamma\ndelta\n").unwrap();
        let root = std::fs::canonicalize(&dir).unwrap();
        // Second file's context is wrong: NOTHING may change.
        let diff = "\
--- a/a.txt
+++ b/a.txt
@@ -1,2 +1,2 @@
 alpha
-beta
+BETA
--- a/b.txt
+++ b/b.txt
@@ -1,2 +1,2 @@
 gamma
-WRONG
+DELTA
";
        let out = tool_patch(&root, &json!({"patch": diff}));
        assert!(out.is_error, "{}", out.content);
        assert!(out.content.contains("context mismatch"), "{}", out.content);
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "alpha\nbeta\n"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("b.txt")).unwrap(),
            "gamma\ndelta\n"
        );
        // Escape path rejected, malformed diff rejected.
        let escape = "--- a/../evil.txt\n+++ b/../evil.txt\n@@ -0,0 +1 @@\n+pwned\n";
        assert!(tool_patch(&root, &json!({"patch": escape})).is_error);
        assert!(
            !dir.parent().unwrap().join("evil.txt").exists()
                || std::fs::read_to_string(dir.parent().unwrap().join("evil.txt"))
                    .map(|t| !t.contains("pwned"))
                    .unwrap_or(true)
        );
        assert!(tool_patch(&root, &json!({"patch": "not a diff"})).is_error);
        assert!(tool_patch(&root, &json!({"patch": ""})).is_error);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn long_running_detection_and_quote_repair() {
        assert!(is_long_running_command("npm run dev --host 0.0.0.0 2>&1 &"));
        assert!(is_long_running_command("pnpm dev"));
        assert!(is_long_running_command("cd app && vite --port 5173"));
        assert!(is_long_running_command("python3 -m http.server 8000"));
        assert!(!is_long_running_command("npm run build"));
        assert!(!is_long_running_command("ls -la && echo done"));
        // Smart-quote command JSON with braces inside the string.
        let avail: Vec<String> = vec!["bash".into()];
        let calls = recover_malformed_tool_calls(
            "{\u{201c}command\u{201d}: \u{201c}mkdir -p src/{a,b}\u{201d}}",
            &avail,
        )
        .unwrap();
        let args: Value = serde_json::from_str(&calls[0].arguments).unwrap();
        assert_eq!(args["command"], json!("mkdir -p src/{a,b}"));
        // Single quotes + trailing comma.
        let v = repair_json_text("{'command': 'echo hi',}").unwrap();
        assert_eq!(v["command"], json!("echo hi"));
        assert_eq!(
            detect_ready_url("Local: http://localhost:5173/ ready").as_deref(),
            Some("http://localhost:5173/")
        );
    }

    #[tokio::test]
    async fn background_bash_returns_immediately_and_kills() {
        let dir = std::env::temp_dir().join(format!("raxor-bg-test-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let root = std::fs::canonicalize(&dir).unwrap();
        let cfg = LlmToolsConfig::default();
        let cancel = AtomicBool::new(false);
        let policy = crate::sandbox::SandboxPolicy::default();
        // Dev-server shape: prints URL, then sleeps forever.
        let started = Instant::now();
        let out = tool_bash(
            &root,
            &json!({
                "command": "echo 'Local: http://127.0.0.1:9/' && sleep 60",
                "background": true, "ready_timeout_ms": 1500,
            }),
            &cfg,
            &cancel,
            &policy,
        )
        .await;
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "background bash blocked: {:?}",
            started.elapsed()
        );
        assert!(!out.is_error, "{}", out.content);
        assert!(
            out.content.contains("[background process] pid="),
            "{}",
            out.content
        );
        assert!(out.content.contains("log=.raxor/logs/"), "{}", out.content);
        let pid: u32 = out
            .content
            .split("pid=")
            .nth(1)
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .parse()
            .unwrap();
        assert!(kill_background_process(pid));
        assert!(!kill_background_process(pid));
        // Foreground shell backgrounding a pipe-holder must not hang.
        let started = Instant::now();
        let out = tool_bash(
            &root,
            &json!({
                "command": "sleep 5 >&2 & echo started",
                "timeout_ms": 5000,
            }),
            &cfg,
            &cancel,
            &policy,
        )
        .await;
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "pipe-holder hung: {:?}",
            started.elapsed()
        );
        let _ = out;
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn steer_inbox_drains_at_boundary_as_labelled_user_turns() {
        let inbox = new_steer_inbox();
        assert_eq!(steer_pending(&inbox), 0);
        steer_push(
            &inbox,
            SteerMessage {
                id: "s1".into(),
                text: "also check beta".into(),
            },
        );
        steer_push(
            &inbox,
            SteerMessage {
                id: "s2".into(),
                text: "skip gamma".into(),
            },
        );
        assert_eq!(steer_pending(&inbox), 2);
        let mut messages = vec![
            json!({"role": "user", "content": "check alpha"}),
            json!({"role": "tool", "content": "alpha ok"}),
        ];
        let drained = steer_drain(&inbox);
        assert_eq!(apply_steer_messages(&mut messages, &drained), 2);
        assert_eq!(steer_pending(&inbox), 0);
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[2]["role"], "user");
        let content = messages[2]["content"].as_str().unwrap();
        assert!(content.contains("steering message"), "{content}");
        assert!(content.ends_with("also check beta"), "{content}");
        assert!(messages[3]["content"]
            .as_str()
            .unwrap()
            .ends_with("skip gamma"));
        // Second drain is empty: applied once, never replayed.
        assert!(steer_drain(&inbox).is_empty());
    }

    #[test]
    fn bash_readonly_classification() {
        assert!(bash_is_readonly(
            "cat src/main.tsx; echo ---; grep -n export node_modules/x/dist/react.d.ts | head -60"
        ));
        assert!(bash_is_readonly("ls -la && find src -type f | sort"));
        assert!(bash_is_readonly("npm view react version; git status"));
        assert!(!bash_is_readonly("cat a > b"));
        assert!(!bash_is_readonly("sed -i s/a/b/ f"));
        assert!(!bash_is_readonly("node -e \"require('fs')\""));
        assert!(!bash_is_readonly("npm install"));
        assert!(!bash_is_readonly("find . -delete"));
    }

    #[test]
    fn harness_digest_cache_stub_changed_and_first() {
        let body = "line one\nline two\n".repeat(200);
        let (first, entry) = digest_apply(None, body.clone(), 1);
        assert_eq!(first, body);
        let (stub, entry2) = digest_apply(Some(&entry), body.clone(), 4);
        assert!(
            stub.contains("[raxor digest] unchanged since turn 1"),
            "{stub}"
        );
        assert!(stub.contains("line one"), "{stub}");
        assert!(stub.len() < body.len() / 4, "stub must save context");
        let changed_body = format!("{body}new line\n");
        let (changed, _) = digest_apply(Some(&entry2), changed_body.clone(), 5);
        assert!(changed.contains("changed since turn 4"), "{changed}");
        assert!(changed.ends_with(&changed_body));
        assert_ne!(content_hash("a"), content_hash("b"));
    }

    #[test]
    fn harness_outline_caps_streak_prefill_adaptive() {
        let lines: Vec<&str> = vec![
            "use std::fmt;",
            "pub fn alpha() {}",
            "let x = 1;",
            "struct Beta;",
            "# Heading",
            "def gamma():",
        ];
        let outline = outline_lines(&lines, 40);
        assert_eq!(outline.len(), 4);
        assert!(outline[0].starts_with("2: pub fn alpha"));
        assert!(read_streak_nudge(11, true, false).is_none());
        assert!(read_streak_nudge(12, true, false)
            .unwrap()
            .contains("writing code"));
        assert!(read_streak_nudge(12, false, false).is_none());
        assert!(read_streak_nudge(5, true, true).is_none());
        assert!(read_streak_nudge(6, true, true).is_some());
        assert!(read_streak_nudge(6, true, false).is_none());
        assert_eq!(prefill_aware_result_cap(12_000, true, Some(31.0)), 4_000);
        assert_eq!(prefill_aware_result_cap(12_000, true, Some(16.0)), 8_000);
        assert_eq!(prefill_aware_result_cap(12_000, true, Some(2.0)), 12_000);
        assert_eq!(prefill_aware_result_cap(12_000, false, Some(31.0)), 12_000);
        assert!(adaptive_lowering_allowed(0));
        assert!(adaptive_lowering_allowed(1));
        assert!(!adaptive_lowering_allowed(2));
        assert!(adaptive_lowering_allowed_for(3, true));
        assert!(!adaptive_lowering_allowed_for(4, true));
        assert!(!adaptive_lowering_allowed_for(2, false));
        assert_eq!(
            adaptive_trigger_percent_floor(30, 60.0, 12_000, 20),
            Some(20)
        );
        assert_eq!(adaptive_trigger_percent_floor(20, 60.0, 12_000, 20), None);
        assert!(retryable_provider_error(
            "LLM provider request failed: error decoding response body"
        ));
        // Local digest: old large write args shrink, latest kept.
        let big = "x".repeat(5_000);
        let mut msgs = vec![
            json!({"role":"assistant","content":null,"tool_calls":[
                {"id":"c1","type":"function","function":{"name":"write",
                 "arguments": json!({"path":"src/a.ts","content":big}).to_string()}}]}),
            json!({"role":"tool","tool_call_id":"c1","content":"created"}),
            json!({"role":"assistant","content":null,"tool_calls":[
                {"id":"c2","type":"function","function":{"name":"write",
                 "arguments": json!({"path":"src/b.ts","content":big}).to_string()}}]}),
        ];
        assert_eq!(digest_old_tool_call_args(&mut msgs), 1);
        let a0 = msgs[0]["tool_calls"][0]["function"]["arguments"]
            .as_str()
            .unwrap();
        assert!(a0.contains("[raxor digest]") && a0.len() < 600);
        let a1 = msgs[2]["tool_calls"][0]["function"]["arguments"]
            .as_str()
            .unwrap();
        assert!(a1.len() > 5_000, "latest tool call kept intact");
        assert_eq!(digest_old_tool_call_args(&mut msgs), 0, "idempotent");
        // Floor still 40 even when budget remains.
        assert_eq!(adaptive_trigger_percent(45, 60.0, 40_000), Some(40));
        assert_eq!(adaptive_trigger_percent(40, 60.0, 40_000), None);
    }

    #[test]
    fn harness_local_read_outline_and_grep_cap() {
        let dir = std::env::temp_dir().join(format!("raxor-harness-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut body = String::new();
        for i in 0..600 {
            if i == 500 {
                body.push_str("pub fn deep_symbol() {}\n");
            } else {
                body.push_str(&format!("filler {i} needle\n"));
            }
        }
        std::fs::write(dir.join("big.rs"), &body).unwrap();
        let local = tool_read(&dir, &json!({"path": "big.rs"}), true);
        assert!(!local.is_error, "{}", local.content);
        assert!(
            local.content.contains("more lines"),
            "{}",
            &local.content[..400]
        );
        assert!(
            local.content.contains("[outline of whole file"),
            "outline missing"
        );
        assert!(local.content.contains("501: pub fn deep_symbol"));
        assert!(
            !local.content.contains("filler 599 needle\n["),
            "local default cap must not return whole file"
        );
        let cancel = AtomicBool::new(false);
        let grep = tool_grep(&dir, &json!({"pattern": "needle"}), &cancel, true);
        assert!(
            grep.content.contains("[truncated at 30 matches]"),
            "{}",
            grep.content
        );
        let grep_cloud = tool_grep(
            &dir,
            &json!({"pattern": "needle", "max_results": 500}),
            &cancel,
            false,
        );
        assert!(
            grep_cloud.content.contains("[truncated at 500 matches]")
                || grep_cloud.content.lines().count() > 100
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn effective_window_memory_aware_not_advertised() {
        // Advertised 1M local: effective defaults 64k, warning,
        // trigger ~50% of effective (not 500k, not hard 32k cap).
        let cfg = tools_config_from_profile(&json!({
            "llm_preset": "omlx",
            "llm_tools_json": {"context_window_tokens": 1_000_000}
        }))
        .unwrap();
        assert_eq!(cfg.effective_window_tokens(), 65_536);
        assert!(cfg.effective_window_warning().unwrap().contains("65536"));
        assert_eq!(cfg.compaction_trigger_percent, 50);
        assert!(cfg.compaction_trigger_chars() / 4 < 33_000);
        // Explicit effective window raises it (no hard cap).
        let cfg = tools_config_from_profile(&json!({
            "llm_preset": "omlx",
            "llm_tools_json": {"context_window_tokens": 1_000_000,
                               "effective_context_window_tokens": 131_072}
        }))
        .unwrap();
        assert_eq!(cfg.effective_window_tokens(), 131_072);
        // KV memory budget derives it: 8 GiB / 128 KiB = 65536.
        let cfg = tools_config_from_profile(&json!({
            "llm_preset": "omlx",
            "llm_tools_json": {"context_window_tokens": 1_000_000,
                               "local_memory_budget_gb": 8,
                               "kv_kb_per_token": 128}
        }))
        .unwrap();
        assert_eq!(cfg.effective_window_tokens(), 65_536);
        assert!(cfg
            .effective_window_warning()
            .unwrap()
            .contains("KV memory budget"));
        // Hosted unchanged, no warning.
        let cfg = tools_config_from_profile(&json!({
            "llm_preset": "generic",
            "llm_tools_json": {"context_window_tokens": 200_000}
        }))
        .unwrap();
        assert_eq!(cfg.effective_window_tokens(), 200_000);
        assert!(cfg.effective_window_warning().is_none());
        // Unknown keys still rejected.
        assert!(parse_tools_config(Some(&json!({"effective_window": 1}))).is_err());
    }

    #[test]
    fn stable_prefix_canonical_and_materially_smaller() {
        let mut messages = vec![
            json!({"role": "user", "content": "goal"}),
            json!({"role": "system", "content": "tools"}),
            json!({"role": "system", "content": "instructions"}),
            json!({"role": "system", "content": "tools"}),
            json!({"role": "assistant", "content": "hi"}),
        ];
        canonicalize_stable_prefix(&mut messages);
        let roles: Vec<&str> = messages
            .iter()
            .map(|m| m["role"].as_str().unwrap())
            .collect();
        assert_eq!(roles, ["system", "system", "user", "assistant"]);
        // Canonical tool-schema JSON: key order normalized.
        let a = canonical_json_value(&json!({"b": 1, "a": {"d": 2, "c": 3}}));
        assert_eq!(a.to_string(), "{\"a\":{\"c\":3,\"d\":2},\"b\":1}");
        assert!(materially_smaller(100_000, 75_000));
        assert!(!materially_smaller(100_000, 75_001));
        assert!(!materially_smaller(100_000, 99_000));
        assert!(!materially_smaller(0, 0));
    }

    #[test]
    fn working_set_delta_externalize_recall() {
        let mut ws = WorkingSet::default();
        ws.observe_file(
            "src/main.rs",
            "pub fn main() {}\nfn helper() {}\n",
            1,
            false,
        );
        ws.observe_ref("abc12345-ref");
        let snap = ws.delta_snapshot(2_500).unwrap();
        assert!(snap.contains("src/main.rs"), "{snap}");
        assert!(snap.contains("pub fn main"), "{snap}");
        assert!(snap.contains("abc12345-ref"), "{snap}");
        // No change -> no snapshot (no token spend).
        assert!(ws.delta_snapshot(2_500).is_none());
        ws.observe_file("src/main.rs", "pub fn main() { changed(); }\n", 2, true);
        let snap = ws.delta_snapshot(2_500).unwrap();
        assert!(snap.contains("modified"), "{snap}");
        let stub = externalized_stub("ref-12345678", "bash", &"x".repeat(5_000), 500);
        assert!(stub.contains("[raxor externalized]"), "{stub}");
        assert!(stub.contains("recall"), "{stub}");
        assert!(stub.len() < 1_500);
        let excerpt = recall_excerpt("a\nneedle here\nb\nc", Some("needle"), 1, 10);
        assert!(excerpt.contains("2: needle here"), "{excerpt}");
        let excerpt = recall_excerpt("a\nb\nc\nd", None, 2, 2);
        assert!(excerpt.contains("lines 2-3 of 4"), "{excerpt}");
    }

    #[test]
    fn deterministic_summary_preserves_code_state() {
        let head = vec![
            json!({"role": "user", "content": "build dashboard"}),
            json!({"role": "assistant", "content": "", "tool_calls": [
                {"function": {"name": "edit", "arguments": "{\"path\":\"src/app.tsx\"}"}},
                {"function": {"name": "bash", "arguments": "{\"command\":\"cargo test -p x\"}"}},
            ]}),
            json!({"role": "tool", "name": "bash", "content":
                "[raxor externalized] bash result stored as ref abcdef12-3456 instead"}),
        ];
        let summary = deterministic_structured_summary(&head);
        assert!(summary.contains("modified files: src/app.tsx"), "{summary}");
        assert!(summary.contains("cargo test -p x"), "{summary}");
        assert!(summary.contains("abcdef12-3456"), "{summary}");
    }
}
