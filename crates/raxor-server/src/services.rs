//! RSI R6 service workflows (docs/SERVICE-WORKFLOWS.md):
//! long-running service instances from a workflow template's
//! script transition or a pinned script handler.
//!
//! A service is a supervised child process, not a workflow run:
//! it binds `127.0.0.1:$PORT` (allocated, conflict-checked),
//! writes artifacts under `lake/services/<id>/artifacts`, and
//! lives until stopped. Lifecycle state is durable
//! (`service_instances` + append-only `service_events`); the
//! in-process registry only holds the live supervisor handle.
//! On server restart, instances last seen starting/running/
//! stopping are reconciled to `failed` (the child is not
//! adopted — an orphan may still hold the port, which the next
//! start's conflict probe then reports honestly).
//!
//! Execution goes through the R4 sandboxed executor
//! (`ExecutionKind::Service`): filesystem allowlist, env
//! allowlist, and rlimit quotas (cpu/memory/file/processes/
//! open-files) apply when a sandboxed backend is configured.
//! Partial by design, documented in SERVICE-WORKFLOWS.md: the
//! R4 wall-time/output quotas are NOT kill switches for a
//! long-running service (log capture is bounded instead, and
//! an optional per-instance `max_lifetime_ms` caps runtime);
//! under the explicit `none` backend nothing is OS-enforced,
//! exactly as for script handlers. A service inherently
//! listens, so it declares network: a sandboxed policy that
//! denies network refuses the start fail-closed instead of
//! letting health checks time out mysteriously.
//!
//! Artifact preview is local-only: authenticated, loopback
//! peer when connection info is present, canonical-path
//! containment (no traversal, no symlink escape), content-type
//! allowlist with `nosniff` + CSP sandbox, size cap.

use crate::auth::AuthIdentity;
use crate::db::{execute, fetch_all, fetch_one};
use crate::routes::{err, not_found, ApiError, ApiResult};
use crate::workflows::{gate, owner};
use crate::AppState;
use axum::{
    extract::{ConnectInfo, Extension, Path, Query, State},
    http::{header, StatusCode},
    response::IntoResponse,
    Json,
};
use raxor_core::{new_id, now_rfc3339};
use raxor_workflow::package::{handler_capabilities, uncovered_grants};
use raxor_workflow::script_handler::{ScriptHandlerSpec, WorkspacePermission};
use raxor_workflow::template::TemplateDefinition;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path as FsPath, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

pub const MAX_LOG_LINES: i64 = 500;
pub const MAX_LOG_LINE_CHARS: usize = 4096;
pub const MAX_PREVIEW_BYTES: u64 = 10 * 1024 * 1024;
pub const MAX_ARTIFACT_LIST: usize = 500;
const DEFAULT_PORT_RANGE: (u16, u16) = (18100, 18299);

// ---------- lifecycle state machine (pure) ----------

/// Allowed lifecycle transitions. `removed` is terminal; a
/// running service must stop before removal. Health is a
/// separate axis (`health_status`), so an unhealthy-but-alive
/// service stays `running` and is shown degraded, not failed.
pub fn allowed_transitions(status: &str) -> &'static [&'static str] {
    match status {
        "created" => &["starting", "removed"],
        "starting" => &["running", "stopping", "failed"],
        "running" => &["stopping", "failed"],
        "stopping" => &["stopped", "failed"],
        "stopped" => &["starting", "removed"],
        "failed" => &["starting", "removed"],
        _ => &[],
    }
}

pub fn can_transition(from: &str, to: &str) -> bool {
    allowed_transitions(from).contains(&to)
}

/// Actions the UI/API may offer for a status.
pub fn allowed_actions(status: &str) -> Vec<&'static str> {
    match status {
        "created" | "stopped" | "failed" => vec!["start", "restart", "delete"],
        "running" => vec!["stop", "restart"],
        "starting" => vec!["stop"],
        _ => vec![],
    }
}

// ---------- health config (pure) ----------

#[derive(Debug, Clone, PartialEq)]
pub struct HealthConfig {
    pub kind: String, // http | tcp | none
    pub path: String,
    pub interval_ms: u64,
    pub timeout_ms: u64,
    pub startup_grace_ms: u64,
    pub failure_threshold: u32,
    pub expect_status: Option<Vec<u16>>,
}

impl Default for HealthConfig {
    fn default() -> Self {
        Self {
            kind: "http".into(),
            path: "/healthz".into(),
            interval_ms: 1000,
            timeout_ms: 1000,
            startup_grace_ms: 30_000,
            failure_threshold: 3,
            expect_status: None,
        }
    }
}

impl HealthConfig {
    pub fn parse(v: &Value) -> Result<Self, ApiError> {
        let mut cfg = HealthConfig::default();
        if v.is_null() {
            return Ok(cfg);
        }
        let obj = v
            .as_object()
            .ok_or_else(|| err(StatusCode::BAD_REQUEST, "health must be an object"))?;
        if let Some(kind) = obj.get("type").and_then(|k| k.as_str()) {
            if !matches!(kind, "http" | "tcp" | "none") {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    "health.type must be http|tcp|none",
                ));
            }
            cfg.kind = kind.to_string();
        }
        if let Some(path) = obj.get("path").and_then(|p| p.as_str()) {
            if !path.starts_with('/') || path.contains("..") || path.len() > 512 {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    "health.path must be an absolute path without ..",
                ));
            }
            cfg.path = path.to_string();
        }
        let num = |key: &str, lo: u64, hi: u64| -> Result<Option<u64>, ApiError> {
            match obj.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(n) => n
                    .as_u64()
                    .filter(|n| *n >= lo && *n <= hi)
                    .map(Some)
                    .ok_or_else(|| {
                        err(
                            StatusCode::BAD_REQUEST,
                            format!("health.{key} must be {lo}..={hi}"),
                        )
                    }),
            }
        };
        if let Some(n) = num("interval_ms", 100, 60_000)? {
            cfg.interval_ms = n;
        }
        if let Some(n) = num("timeout_ms", 50, 30_000)? {
            cfg.timeout_ms = n;
        }
        if let Some(n) = num("startup_grace_ms", 500, 600_000)? {
            cfg.startup_grace_ms = n;
        }
        if let Some(n) = num("failure_threshold", 1, 100)? {
            cfg.failure_threshold = n as u32;
        }
        if let Some(list) = obj.get("expect_status").filter(|v| !v.is_null()) {
            let arr = list.as_array().ok_or_else(|| {
                err(
                    StatusCode::BAD_REQUEST,
                    "health.expect_status must be an array",
                )
            })?;
            let mut codes = Vec::new();
            for c in arr {
                let code = c
                    .as_u64()
                    .filter(|c| (100..=599).contains(c))
                    .ok_or_else(|| {
                        err(
                            StatusCode::BAD_REQUEST,
                            "health.expect_status codes must be 100..=599",
                        )
                    })?;
                codes.push(code as u16);
            }
            if codes.is_empty() {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    "health.expect_status must not be empty",
                ));
            }
            cfg.expect_status = Some(codes);
        }
        Ok(cfg)
    }

    pub fn to_json(&self) -> Value {
        json!({
            "type": self.kind, "path": self.path,
            "interval_ms": self.interval_ms,
            "timeout_ms": self.timeout_ms,
            "startup_grace_ms": self.startup_grace_ms,
            "failure_threshold": self.failure_threshold,
            "expect_status": self.expect_status,
        })
    }

    pub fn status_ok(&self, code: u16) -> bool {
        match &self.expect_status {
            Some(codes) => codes.contains(&code),
            None => (200..400).contains(&code),
        }
    }
}

// ---------- ports (pure + probe) ----------

pub fn parse_port_range(raw: Option<&str>) -> (u16, u16) {
    let Some(raw) = raw else {
        return DEFAULT_PORT_RANGE;
    };
    let Some((lo, hi)) = raw.split_once('-') else {
        return DEFAULT_PORT_RANGE;
    };
    match (lo.trim().parse::<u16>(), hi.trim().parse::<u16>()) {
        (Ok(lo), Ok(hi)) if lo >= 1024 && hi >= lo => (lo, hi),
        _ => DEFAULT_PORT_RANGE,
    }
}

pub fn port_range() -> (u16, u16) {
    parse_port_range(std::env::var("RAXOR_SERVICE_PORT_RANGE").ok().as_deref())
}

/// True when nothing is listening on 127.0.0.1:port right now.
/// Probe-then-release: the child binds a moment later, so a
/// race is possible and surfaces as a failed start with the
/// child's own bind error in its logs (documented).
pub fn port_free(port: u16) -> bool {
    std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
}

fn validate_requested_port(port: u64) -> Result<u16, ApiError> {
    if !(1024..=65535).contains(&port) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "port must be 1024..=65535 (or 0/null for auto-allocation)",
        ));
    }
    Ok(port as u16)
}

// ---------- preview safety (pure) ----------

pub fn content_type_for(path: &FsPath) -> (&'static str, bool) {
    // (mime, inline-safe). Anything not listed is served as an
    // attachment octet-stream, never sniffed into HTML.
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" => ("text/html; charset=utf-8", true),
        "css" => ("text/css; charset=utf-8", true),
        "js" | "mjs" => ("text/javascript; charset=utf-8", true),
        "json" => ("application/json", true),
        "txt" | "md" | "log" => ("text/plain; charset=utf-8", true),
        "png" => ("image/png", true),
        "jpg" | "jpeg" => ("image/jpeg", true),
        "gif" => ("image/gif", true),
        "webp" => ("image/webp", true),
        "svg" => ("image/svg+xml", true),
        "ico" => ("image/x-icon", true),
        "pdf" => ("application/pdf", true),
        "wasm" => ("application/wasm", true),
        "woff2" => ("font/woff2", true),
        "woff" => ("font/woff", true),
        _ => ("application/octet-stream", false),
    }
}

fn percent_decode(seg: &str) -> Option<String> {
    let bytes = seg.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = seg.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Resolve a preview path inside `root`, rejecting traversal,
/// absolute paths, backslashes, NULs, and symlink escapes.
/// Directories resolve to their index.html. Returns the
/// canonical file path.
pub fn resolve_preview_path(root: &FsPath, raw: &str) -> Result<PathBuf, ApiError> {
    let root_canon = std::fs::canonicalize(root).map_err(|_| not_found("artifact"))?;
    let mut target = root_canon.clone();
    for seg in raw.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        let decoded = percent_decode(seg)
            .ok_or_else(|| err(StatusCode::BAD_REQUEST, "invalid preview path encoding"))?;
        if decoded == ".."
            || decoded.contains('/')
            || decoded.contains('\\')
            || decoded.contains('\0')
        {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "preview path traversal is refused",
            ));
        }
        target.push(decoded);
    }
    if target.is_dir() {
        target.push("index.html");
    }
    let canon = std::fs::canonicalize(&target).map_err(|_| not_found("artifact"))?;
    if !canon.starts_with(&root_canon) || !canon.is_file() {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "preview path escapes the artifact directory",
        ));
    }
    Ok(canon)
}

pub fn truncate_log_line(line: &str) -> String {
    if line.chars().count() <= MAX_LOG_LINE_CHARS {
        line.to_string()
    } else {
        let mut out: String = line.chars().take(MAX_LOG_LINE_CHARS).collect();
        out.push_str("…[truncated]");
        out
    }
}

// ---------- live registry ----------

pub struct LiveService {
    pub generation: i64,
    pub pid: Option<u32>,
    pub stop: tokio::sync::watch::Sender<bool>,
}

pub type ServiceRegistry = Arc<Mutex<HashMap<String, LiveService>>>;

pub fn new_registry() -> ServiceRegistry {
    Arc::new(Mutex::new(HashMap::new()))
}

// ---------- persistence helpers ----------

async fn record_event(st: &AppState, id: &str, owner_id: &str, kind: &str, detail: Value) {
    let _ = execute(
        &st.pool,
        "INSERT INTO service_events (id, service_instance_id, owner_id, kind, detail_json, created_at) VALUES (?,?,?,?,?,?)",
        &[json!(new_id()), json!(id), json!(owner_id), json!(kind),
          json!(detail.to_string()), json!(now_rfc3339())],
    )
    .await;
}

/// Durable transition with state-machine check. Returns false
/// when the current status does not allow it (race-safe: the
/// UPDATE is conditional on the expected-from set).
async fn transition(
    st: &AppState,
    id: &str,
    owner_id: &str,
    to: &str,
    extra_sql: &str,
    extra_binds: &[Value],
    detail: Value,
) -> bool {
    let Some(row) = fetch_one(
        &st.pool,
        "SELECT status FROM service_instances WHERE id = ?",
        &[json!(id)],
    )
    .await
    .ok()
    .flatten() else {
        return false;
    };
    let from = row["status"].as_str().unwrap_or("").to_string();
    if !can_transition(&from, to) {
        return false;
    }
    let mut binds: Vec<Value> = vec![json!(to), json!(now_rfc3339())];
    binds.extend(extra_binds.iter().cloned());
    binds.push(json!(id));
    binds.push(json!(from.clone()));
    let sql = format!(
        "UPDATE service_instances SET status = ?, updated_at = ? {extra_sql} \
         WHERE id = ? AND status = ?"
    );
    match execute(&st.pool, &sql, &binds).await {
        Ok(1) => {
            let mut d = detail;
            if let Some(obj) = d.as_object_mut() {
                obj.insert("from".into(), json!(from));
                obj.insert("to".into(), json!(to));
            }
            record_event(st, id, owner_id, &format!("status_{to}"), d).await;
            true
        }
        _ => false,
    }
}

async fn owned_row(st: &AppState, owner_id: &str, id: &str) -> Result<Value, ApiError> {
    fetch_one(
        &st.pool,
        "SELECT * FROM service_instances WHERE id = ? AND owner_id = ? AND deleted_at IS NULL",
        &[json!(id), json!(owner_id)],
    )
    .await?
    .ok_or_else(|| not_found("service instance"))
}

fn spec_of(row: &Value) -> Result<ScriptHandlerSpec, ApiError> {
    serde_json::from_value(row["spec_json"].clone()).map_err(|e| {
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("stored service handler spec is invalid: {e}"),
        )
    })
}

pub fn instance_view(st: &AppState, row: &Value) -> Value {
    let id = row["id"].as_str().unwrap_or("");
    let port = row["port"].as_i64();
    let status = row["status"].as_str().unwrap_or("");
    let live = st
        .services
        .lock()
        .map(|r| r.contains_key(id))
        .unwrap_or(false);
    json!({
        "id": id,
        "name": row["name"],
        "owner_id": row["owner_id"],
        "source_kind": row["source_kind"],
        "source": row["source_json"],
        "handler": {
            "handler_key": row["spec_json"]["handler_key"],
            "language": row["spec_json"]["language"],
            "version": row["spec_json"]["version"],
            "effect_class": row["spec_json"]["effect_class"],
            "mutating": row["spec_json"]["mutating"],
            "permissions": row["spec_json"]["permissions"],
        },
        "params": row["params_json"],
        "config": row["config_json"],
        "status": status,
        "degraded": status == "running" && row["health_status"] == "unhealthy",
        "health_status": row["health_status"],
        "health": row["health_json"],
        "health_detail": row["health_detail_json"],
        "last_health_at": row["last_health_at"],
        "port": port,
        "pid": row["pid"],
        "live": live,
        "url": port.map(|p| format!("http://127.0.0.1:{p}/")),
        "preview_path": format!("/api/v1/services/{id}/preview/"),
        "restart_policy": row["restart_policy"],
        "max_restarts": row["max_restarts"],
        "restart_count": row["restart_count"],
        "generation": row["generation"],
        "workspace_id": row["workspace_id"],
        "artifact_dir": row["artifact_dir"],
        "sandbox": row["sandbox_json"],
        "quotas": st.cfg.sandbox.quotas.to_json(),
        "quota_note": "R4 rlimit quotas (cpu/memory/file/processes/open-files) \
            apply under a sandboxed backend; wall/output quotas do not kill a \
            long-running service (logs are bounded instead, max_lifetime_ms caps \
            runtime when set). Under backend=none nothing is OS-enforced.",
        "last_error": row["last_error"],
        "exit_code": row["exit_code"],
        "started_at": row["started_at"],
        "stopped_at": row["stopped_at"],
        "created_at": row["created_at"],
        "updated_at": row["updated_at"],
        "allowed_actions": allowed_actions(status),
    })
}

// ---------- source resolution ----------

struct ResolvedSource {
    source_json: Value,
    spec: ScriptHandlerSpec,
    source_text: String,
    repo_id: String,
    args: Value,
}

fn entry_to_source(
    entry: &Value,
    source_json: Value,
    args: Value,
) -> Result<ResolvedSource, ApiError> {
    let spec: ScriptHandlerSpec =
        serde_json::from_value(entry["spec_json"].clone()).map_err(|e| {
            err(
                StatusCode::BAD_REQUEST,
                format!("handler spec invalid: {e}"),
            )
        })?;
    Ok(ResolvedSource {
        source_json,
        spec,
        source_text: entry["source_text"].as_str().unwrap_or("").to_string(),
        repo_id: entry["repo_id"].as_str().unwrap_or("").to_string(),
        args,
    })
}

async fn resolve_handler_source(
    st: &AppState,
    owner_id: &str,
    source: &Value,
) -> Result<ResolvedSource, ApiError> {
    let key = source["handler_key"].as_str().unwrap_or("").trim();
    if key.is_empty() {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "source.handler_key is required",
        ));
    }
    let repo_id = source["repo_id"].as_str().filter(|s| !s.is_empty());
    let commit = source["commit_sha"].as_str().filter(|s| !s.is_empty());
    let entries = if commit.is_some() {
        crate::handler_registry::all_entries(st, owner_id).await?
    } else {
        crate::handler_registry::current_entries(st, owner_id).await?
    };
    let matches: Vec<&Value> = entries
        .iter()
        .filter(|e| {
            e["handler_key"].as_str() == Some(key)
                && repo_id
                    .map(|r| e["repo_id"].as_str() == Some(r))
                    .unwrap_or(true)
                && commit
                    .map(|c| e["commit_sha"].as_str() == Some(c))
                    .unwrap_or(true)
        })
        .collect();
    let entry = match matches.as_slice() {
        [one] => *one,
        [] => {
            return Err(err(
                StatusCode::NOT_FOUND,
                format!("script handler {key} not found in the registry (current entries; supply repo_id/commit_sha for a pinned entry)"),
            ))
        }
        many => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!(
                    "script handler {key} exists in {} registries/commits; supply source.repo_id (and commit_sha) to pin one",
                    many.len()
                ),
            ))
        }
    };
    let source_json = json!({
        "kind": "handler", "handler_key": key,
        "repo_id": entry["repo_id"], "commit_sha": entry["commit_sha"],
        "source_hash": entry["source_hash"], "version": entry["version"],
    });
    entry_to_source(entry, source_json, json!({}))
}

async fn resolve_template_source(
    st: &AppState,
    owner_id: &str,
    source: &Value,
) -> Result<ResolvedSource, ApiError> {
    let template_id = source["template_id"].as_str().unwrap_or("").trim();
    if template_id.is_empty() {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "source.template_id is required",
        ));
    }
    let template = fetch_one(
        &st.pool,
        "SELECT * FROM workflow_templates WHERE id = ? AND (owner_id = ? OR owner_id = 'system') AND archived_at IS NULL",
        &[json!(template_id), json!(owner_id)],
    )
    .await?
    .ok_or_else(|| not_found("workflow template"))?;
    let revision = if let Some(rev_id) = source["revision_id"].as_str().filter(|s| !s.is_empty()) {
        fetch_one(
            &st.pool,
            "SELECT * FROM workflow_template_revisions WHERE id = ? AND workflow_template_id = ?",
            &[json!(rev_id), json!(template_id)],
        )
        .await?
        .ok_or_else(|| not_found("workflow template revision"))?
    } else {
        fetch_one(
            &st.pool,
            "SELECT * FROM workflow_template_revisions WHERE workflow_template_id = ? AND status = 'published' ORDER BY revision DESC LIMIT 1",
            &[json!(template_id)],
        )
        .await?
        .ok_or_else(|| {
            err(StatusCode::CONFLICT, "workflow template has no published revision; publish one before creating a service from it")
        })?
    };
    if revision["status"].as_str() != Some("published") {
        return Err(err(
            StatusCode::CONFLICT,
            "workflow template revision is not published",
        ));
    }
    let def: TemplateDefinition = serde_json::from_value(revision["definition_json"].clone())
        .map_err(|e| {
            err(
                StatusCode::BAD_REQUEST,
                format!("template definition invalid: {e}"),
            )
        })?;
    // Script transitions only: a builtin/agent transition has no
    // long-running process to supervise.
    let script: Vec<_> = def
        .transitions
        .iter()
        .filter(|t| {
            t.handler_pin.is_some()
                || raxor_workflow::template::lookup_handler(
                    &t.handler_key,
                    t.handler_schema_version,
                )
                .is_none()
        })
        .collect();
    let wanted = source["transition_key"].as_str().filter(|s| !s.is_empty());
    let transition = match wanted {
        Some(key) => script
            .iter()
            .find(|t| t.key == key)
            .copied()
            .ok_or_else(|| {
                err(
                    StatusCode::BAD_REQUEST,
                    format!("transition {key} is not a script-handler transition of this template"),
                )
            })?,
        None => match script.as_slice() {
            [one] => *one,
            [] => {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    "template has no script-handler transition to run as a service",
                ))
            }
            many => {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "template has {} script transitions ({}); supply source.transition_key",
                        many.len(),
                        many.iter()
                            .map(|t| t.key.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                ))
            }
        },
    };
    // Resolve the pinned (or current) handler entry.
    let entries = crate::handler_registry::all_entries(st, owner_id).await?;
    let entry = entries
        .iter()
        .find(|e| {
            e["handler_key"].as_str() == Some(transition.handler_key.as_str())
                && transition
                    .handler_pin
                    .as_ref()
                    .map(|pin| {
                        e["repo_id"].as_str() == Some(pin.registry_id.as_str())
                            && e["commit_sha"].as_str() == Some(pin.commit_sha.as_str())
                            && e["source_hash"].as_str() == Some(pin.source_hash.as_str())
                    })
                    .unwrap_or(true)
        })
        .ok_or_else(|| {
            err(
                StatusCode::CONFLICT,
                format!(
                    "pinned handler {} for transition {} is missing from the registry",
                    transition.handler_key, transition.key
                ),
            )
        })?;
    let source_json = json!({
        "kind": "template", "template_id": template_id,
        "template_name": template["name"],
        "revision_id": revision["id"], "revision": revision["revision"],
        "transition_key": transition.key,
        "handler_key": transition.handler_key,
        "repo_id": entry["repo_id"], "commit_sha": entry["commit_sha"],
        "source_hash": entry["source_hash"], "version": entry["version"],
    });
    entry_to_source(entry, source_json, transition.args.clone())
}

/// R5 grant ceiling for package-installed handlers: the package
/// must still be installed and the granted subset must cover the
/// handler's capabilities plus `network` (a service listens).
async fn enforce_package_grant_for_service(
    st: &AppState,
    owner_id: &str,
    resolved: &ResolvedSource,
) -> Result<(), ApiError> {
    let install = fetch_one(
        &st.pool,
        "SELECT * FROM package_installs WHERE handler_repo_id = ? AND owner_id = ?",
        &[json!(resolved.repo_id), json!(owner_id)],
    )
    .await?;
    let Some(install) = install else {
        return Ok(());
    };
    if install["status"].as_str() != Some("installed") {
        return Err(err(
            StatusCode::FORBIDDEN,
            format!(
                "package_grant_denied: package {} is {} (not installed); refusing to run its handler as a service",
                install["name"].as_str().unwrap_or("?"),
                install["status"].as_str().unwrap_or("?")
            ),
        ));
    }
    let granted: Vec<String> = install["granted_json"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let mut needed = handler_capabilities(&resolved.spec).grant_ids();
    if !needed.iter().any(|g| g == "network") {
        needed.push("network".into());
    }
    let uncovered = uncovered_grants(&granted, &needed);
    if uncovered.is_empty() {
        Ok(())
    } else {
        Err(err(
            StatusCode::FORBIDDEN,
            format!(
                "package_grant_denied: service needs capabilities not granted at install: {} (granted: {})",
                uncovered.join(", "),
                granted.join(", ")
            ),
        ))
    }
}

async fn allocate_port(st: &AppState, requested: Option<u16>) -> Result<u16, ApiError> {
    let used: Vec<i64> = fetch_all(
        &st.pool,
        "SELECT port FROM service_instances WHERE port IS NOT NULL AND deleted_at IS NULL",
        &[],
    )
    .await?
    .iter()
    .filter_map(|r| r["port"].as_i64())
    .collect();
    if let Some(port) = requested {
        if used.contains(&(port as i64)) {
            return Err(err(
                StatusCode::CONFLICT,
                format!(
                    "port_conflict: port {port} is already allocated to another service instance"
                ),
            ));
        }
        if !port_free(port) {
            return Err(err(
                StatusCode::CONFLICT,
                format!("port_conflict: port {port} is already in use on 127.0.0.1"),
            ));
        }
        return Ok(port);
    }
    let (lo, hi) = port_range();
    for port in lo..=hi {
        if !used.contains(&(port as i64)) && port_free(port) {
            return Ok(port);
        }
    }
    Err(err(
        StatusCode::CONFLICT,
        format!(
            "port_conflict: no free port in allocation range {lo}-{hi} (RAXOR_SERVICE_PORT_RANGE)"
        ),
    ))
}

// ---------- CRUD endpoints ----------

/// POST /api/v1/services — create (and optionally start) a
/// long-running service instance from a handler or template.
pub async fn create_service(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let name = body["name"].as_str().unwrap_or("").trim().to_string();
    if name.is_empty() || name.chars().count() > 200 {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "name is required (max 200 chars)",
        ));
    }
    let source = body.get("source").cloned().unwrap_or(Value::Null);
    let kind = source["kind"].as_str().unwrap_or("");
    let resolved = match kind {
        "handler" => resolve_handler_source(&st, &owner_id, &source).await?,
        "template" => resolve_template_source(&st, &owner_id, &source).await?,
        _ => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "source.kind must be handler|template",
            ))
        }
    };
    enforce_package_grant_for_service(&st, &owner_id, &resolved).await?;
    let health = HealthConfig::parse(body.get("health").unwrap_or(&Value::Null))?;
    let restart_policy = body["restart_policy"].as_str().unwrap_or("never");
    if !matches!(restart_policy, "never" | "on_failure" | "always") {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "restart_policy must be never|on_failure|always",
        ));
    }
    let max_restarts = body["max_restarts"].as_i64().unwrap_or(0);
    if !(0..=100).contains(&max_restarts) {
        return Err(err(StatusCode::BAD_REQUEST, "max_restarts must be 0..=100"));
    }
    let params = if body["params"].is_object() {
        body["params"].clone()
    } else if body["params"].is_null() {
        json!({})
    } else {
        return Err(err(StatusCode::BAD_REQUEST, "params must be an object"));
    };
    let workspace_id = body["workspace_id"].as_str().filter(|s| !s.is_empty());
    if let Some(ws) = workspace_id {
        let row = fetch_one(
            &st.pool,
            "SELECT id FROM workspaces WHERE id = ? AND (owner_id = ? OR owner_id = 'local') AND archived_at IS NULL",
            &[json!(ws), json!(owner_id)],
        )
        .await?;
        if row.is_none() {
            return Err(not_found("workspace"));
        }
    }
    let requested_port = match body.get("port") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_u64() {
            Some(0) => None,
            Some(p) => Some(validate_requested_port(p)?),
            None => return Err(err(StatusCode::BAD_REQUEST, "port must be a number")),
        },
    };
    let port = allocate_port(&st, requested_port).await?;
    let id = new_id();
    let artifact_dir = st.cfg.lake_dir.join("services").join(&id).join("artifacts");
    std::fs::create_dir_all(&artifact_dir).map_err(|e| {
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("cannot create artifact dir: {e}"),
        )
    })?;
    let config = json!({
        "args": resolved.args,
        "stop_grace_ms": body["stop_grace_ms"].as_u64().filter(|n| (100..=60_000).contains(n)).unwrap_or(3000),
        "max_lifetime_ms": body["max_lifetime_ms"].as_u64().filter(|n| *n >= 1000),
        "log_lines": MAX_LOG_LINES,
    });
    let now = now_rfc3339();
    execute(
        &st.pool,
        "INSERT INTO service_instances (id, owner_id, name, source_kind, source_json, spec_json, source_text, params_json, config_json, status, health_status, health_json, health_detail_json, port, restart_policy, max_restarts, workspace_id, artifact_dir, created_at, updated_at) VALUES (?,?,?,?,?,?,?,?,?,'created','unknown',?,?,?, ?,?,?,?, ?,?)",
        &[
            json!(id), json!(owner_id), json!(name), json!(kind),
            json!(resolved.source_json.to_string()),
            json!(serde_json::to_string(&resolved.spec).unwrap_or_default()),
            json!(resolved.source_text),
            json!(params.to_string()), json!(config.to_string()),
            json!(health.to_json().to_string()), json!("{}"),
            json!(port as i64), json!(restart_policy), json!(max_restarts),
            json!(workspace_id), json!(artifact_dir.to_string_lossy().to_string()),
            json!(now.clone()), json!(now),
        ],
    )
    .await
    .map_err(|e| {
        let msg = e.to_string();
        if msg.contains("UNIQUE") || msg.contains("unique") {
            err(StatusCode::CONFLICT, format!("port_conflict: port {port} was allocated concurrently"))
        } else {
            ApiError::from(e)
        }
    })?;
    record_event(
        &st,
        &id,
        &owner_id,
        "created",
        json!({
            "source": resolved.source_json, "port": port,
            "restart_policy": restart_policy,
        }),
    )
    .await;
    if body["auto_start"].as_bool() == Some(true) {
        start_inner(&st, &owner_id, &id).await?;
    }
    let row = owned_row(&st, &owner_id, &id).await?;
    Ok((StatusCode::CREATED, Json(instance_view(&st, &row))).into_response())
}

/// GET /api/v1/services
pub async fn list_services(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let rows = fetch_all(
        &st.pool,
        "SELECT * FROM service_instances WHERE owner_id = ? AND deleted_at IS NULL ORDER BY created_at DESC",
        &[json!(owner_id)],
    )
    .await?;
    Ok(Json(json!({
        "items": rows.iter().map(|r| instance_view(&st, r)).collect::<Vec<_>>(),
        "port_range": { "lo": port_range().0, "hi": port_range().1 },
    }))
    .into_response())
}

/// GET /api/v1/services/{id}
pub async fn get_service(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let row = owned_row(&st, &owner_id, &id).await?;
    Ok(Json(instance_view(&st, &row)).into_response())
}

/// DELETE /api/v1/services/{id} — only when not live; frees the
/// port allocation, keeps the row (status removed) + logs/events
/// for provenance.
pub async fn delete_service(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let row = owned_row(&st, &owner_id, &id).await?;
    let status = row["status"].as_str().unwrap_or("");
    if !can_transition(status, "removed") {
        return Err(err(
            StatusCode::CONFLICT,
            format!(
                "service is {status}; stop it before deleting (allowed actions: {})",
                allowed_actions(status).join(", ")
            ),
        ));
    }
    let now = now_rfc3339();
    execute(
        &st.pool,
        "UPDATE service_instances SET status = 'removed', deleted_at = ?, pid = NULL, updated_at = ? WHERE id = ? AND owner_id = ?",
        &[json!(now.clone()), json!(now), json!(id), json!(owner_id)],
    )
    .await?;
    record_event(
        &st,
        &id,
        &owner_id,
        "removed",
        json!({"port_freed": row["port"]}),
    )
    .await;
    Ok(Json(json!({"id": id, "status": "removed", "port_freed": row["port"]})).into_response())
}

// ---------- health probing ----------

pub async fn probe_health(cfg: &HealthConfig, port: u16) -> (bool, Value) {
    if cfg.kind == "none" {
        return (
            true,
            json!({"type": "none", "detail": "no health check configured"}),
        );
    }
    let timeout = Duration::from_millis(cfg.timeout_ms);
    let connect =
        tokio::time::timeout(timeout, tokio::net::TcpStream::connect(("127.0.0.1", port))).await;
    let mut stream = match connect {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => return (false, json!({"type": cfg.kind, "error": e.to_string()})),
        Err(_) => return (false, json!({"type": cfg.kind, "error": "connect timeout"})),
    };
    if cfg.kind == "tcp" {
        return (true, json!({"type": "tcp", "detail": "connect ok"}));
    }
    let req = format!(
        "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nUser-Agent: raxor-service-health\r\n\r\n",
        cfg.path
    );
    if stream.write_all(req.as_bytes()).await.is_err() {
        return (false, json!({"type": "http", "error": "write failed"}));
    }
    let mut buf = vec![0u8; 4096];
    let read = tokio::time::timeout(timeout, stream.read(&mut buf)).await;
    let n = match read {
        Ok(Ok(n)) if n > 0 => n,
        _ => return (false, json!({"type": "http", "error": "no response"})),
    };
    let head = String::from_utf8_lossy(&buf[..n]);
    let code: Option<u16> = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse().ok());
    match code {
        Some(code) => (
            cfg.status_ok(code),
            json!({"type": "http", "path": cfg.path, "status": code}),
        ),
        None => (
            false,
            json!({"type": "http", "error": "unparseable response"}),
        ),
    }
}

// ---------- log capture (bounded) ----------

async fn append_log(st: &AppState, id: &str, seq: &AtomicI64, stream: &str, line: &str) {
    let n = seq.fetch_add(1, Ordering::SeqCst) + 1;
    let _ = execute(
        &st.pool,
        "INSERT INTO service_logs (id, service_instance_id, seq, stream, line, created_at) VALUES (?,?,?,?,?,?)",
        &[json!(new_id()), json!(id), json!(n), json!(stream),
          json!(truncate_log_line(line)), json!(now_rfc3339())],
    )
    .await;
    // Bounded retention: keep only the newest MAX_LOG_LINES.
    if n % 50 == 0 {
        let _ = execute(
            &st.pool,
            "DELETE FROM service_logs WHERE service_instance_id = ? AND seq <= ?",
            &[json!(id), json!(n - MAX_LOG_LINES)],
        )
        .await;
    }
}

fn spawn_log_reader<R>(
    st: AppState,
    id: String,
    seq: Arc<AtomicI64>,
    stream: &'static str,
    pipe: Option<R>,
) where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    let Some(pipe) = pipe else { return };
    tokio::spawn(async move {
        let mut lines = BufReader::new(pipe).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            append_log(&st, &id, &seq, stream, &line).await;
        }
    });
}

// ---------- supervisor ----------

#[cfg(unix)]
fn signal_group(pid: u32, sig: i32) {
    // Child is spawned in its own process group (process_group(0)),
    // so the group id is the child pid; grandchildren that did not
    // setsid are stopped with it.
    unsafe {
        libc::killpg(pid as libc::pid_t, sig);
    }
}

struct Spawned {
    child: tokio::process::Child,
    pid: u32,
    // Held until exit so the sandbox tmp dir survives.
    _prepared: crate::sandbox::PreparedCommand,
}

async fn spawn_child(st: &AppState, row: &Value) -> Result<Spawned, ApiError> {
    let spec = spec_of(row)?;
    let id = row["id"].as_str().unwrap_or("").to_string();
    let port = row["port"].as_i64().unwrap_or(0) as u16;
    // Materialise the pinned source snapshot, content-addressed
    // by source hash like script handlers — never a working tree.
    let source_hash = row["source_json"]["source_hash"]
        .as_str()
        .unwrap_or("unknown");
    let cache_dir = st.cfg.lake_dir.join("handler-cache").join(source_hash);
    std::fs::create_dir_all(&cache_dir)
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let script_path = cache_dir.join(&spec.entry);
    if !script_path.exists() {
        let tmp = cache_dir.join(format!(".tmp-{}", new_id()));
        std::fs::write(&tmp, row["source_text"].as_str().unwrap_or(""))
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let _ = std::fs::rename(&tmp, &script_path);
    }
    let home_dir = st.cfg.lake_dir.join("services").join(&id).join("home");
    let artifact_dir = PathBuf::from(row["artifact_dir"].as_str().unwrap_or(""));
    std::fs::create_dir_all(&home_dir).ok();
    std::fs::create_dir_all(&artifact_dir).ok();

    let workspace_root: Option<PathBuf> = match row["workspace_id"].as_str() {
        Some(ws) => fetch_one(
            &st.pool,
            "SELECT root_path FROM workspaces WHERE id = ?",
            &[json!(ws)],
        )
        .await
        .ok()
        .flatten()
        .and_then(|r| r["root_path"].as_str().map(PathBuf::from)),
        None => None,
    };
    let cwd = match (&workspace_root, spec.permissions.workspace) {
        (Some(root), WorkspacePermission::Read | WorkspacePermission::Write) => root.clone(),
        _ => home_dir.clone(),
    };

    let mut env: Vec<(String, String)> = Vec::new();
    for name in &spec.permissions.env {
        if let Ok(value) = std::env::var(name) {
            env.push((name.clone(), value));
        }
    }
    env.push(("HOME".into(), home_dir.to_string_lossy().to_string()));
    env.push(("PYTHONDONTWRITEBYTECODE".into(), "1".into()));
    env.push(("HOST".into(), "127.0.0.1".into()));
    env.push(("PORT".into(), port.to_string()));
    env.push(("RAXOR_SERVICE_HOST".into(), "127.0.0.1".into()));
    env.push(("RAXOR_SERVICE_PORT".into(), port.to_string()));
    env.push(("RAXOR_SERVICE_ID".into(), id.clone()));
    env.push((
        "RAXOR_SERVICE_NAME".into(),
        row["name"].as_str().unwrap_or("").into(),
    ));
    env.push((
        "RAXOR_ARTIFACT_DIR".into(),
        artifact_dir.to_string_lossy().to_string(),
    ));
    env.push(("RAXOR_HANDLER_KEY".into(), spec.handler_key.clone()));
    env.push((
        "RAXOR_SERVICE_PARAMS_JSON".into(),
        row["params_json"].to_string(),
    ));
    if let Some(root) = &workspace_root {
        env.push((
            "RAXOR_WORKSPACE_ROOT".into(),
            root.to_string_lossy().to_string(),
        ));
    }

    let mut read_write = vec![home_dir.clone(), artifact_dir.clone()];
    let mut read_only = vec![cache_dir.clone()];
    if let Some(root) = &workspace_root {
        match spec.permissions.workspace {
            WorkspacePermission::Write => read_write.push(root.clone()),
            WorkspacePermission::Read => read_only.push(root.clone()),
            WorkspacePermission::None => {}
        }
    }
    let mut prepared = crate::sandbox::SandboxExecutor::new(st.cfg.sandbox.clone())
        .prepare(&crate::sandbox::ExecutionRequest {
            kind: crate::sandbox::ExecutionKind::Service,
            program: spec.language.interpreter().to_string(),
            args: vec![script_path.to_string_lossy().to_string()],
            cwd,
            env,
            fs: crate::sandbox::FsAccess {
                read_write,
                read_only,
            },
            // A service listens by definition.
            network_declared: true,
            timeout_ms: None,
            max_output_bytes: None,
        })
        .map_err(|e| err(StatusCode::CONFLICT, format!("{}: {}", e.code, e.message)))?;
    if prepared.backend.sandboxed() && !prepared.network_allowed {
        return Err(err(
            StatusCode::CONFLICT,
            "service_network_denied: the R4 sandbox network policy denies egress/listening \
             for this service; set RAXOR_SANDBOX_NETWORK=declared|allow to run sandboxed services",
        ));
    }
    let sandbox_summary = prepared.summary.clone();
    prepared
        .command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    prepared.command.process_group(0);
    let mut child = prepared.command.spawn().map_err(|e| {
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "failed to spawn {} for service: {e}",
                spec.language.interpreter()
            ),
        )
    })?;
    let pid = child.id().unwrap_or(0);
    // Envelope on stdin (same shape as script handlers), then EOF:
    // a service reads its config once and serves.
    if let Some(mut stdin) = child.stdin.take() {
        let envelope = json!({
            "input": row["params_json"],
            "args": row["config_json"]["args"],
            "params": row["params_json"],
            "inputs": {},
            "context": {
                "service_instance_id": id,
                "handler_key": spec.handler_key,
                "port": port, "host": "127.0.0.1",
                "artifact_dir": artifact_dir.to_string_lossy(),
                "workspace_root": workspace_root.as_ref().map(|p| p.to_string_lossy().to_string()),
            },
        });
        tokio::spawn(async move {
            let _ = stdin.write_all(envelope.to_string().as_bytes()).await;
            let _ = stdin.shutdown().await;
        });
    }
    let _ = execute(
        &st.pool,
        "UPDATE service_instances SET pid = ?, sandbox_json = ?, updated_at = ? WHERE id = ?",
        &[
            json!(pid as i64),
            json!(sandbox_summary.to_string()),
            json!(now_rfc3339()),
            json!(id),
        ],
    )
    .await;
    Ok(Spawned {
        child,
        pid,
        _prepared: prepared,
    })
}

enum AttemptOutcome {
    Stopped,
    Exited(Option<i32>, String),
    LifetimeExceeded,
}

#[allow(clippy::too_many_arguments)]
async fn run_attempt(
    st: &AppState,
    row: &Value,
    owner_id: &str,
    health: &HealthConfig,
    seq: &Arc<AtomicI64>,
    stop_rx: &mut tokio::sync::watch::Receiver<bool>,
) -> AttemptOutcome {
    let id = row["id"].as_str().unwrap_or("").to_string();
    let port = row["port"].as_i64().unwrap_or(0) as u16;
    let mut spawned = match spawn_child(st, row).await {
        Ok(s) => s,
        Err(e) => {
            append_log(st, &id, seq, "system", &format!("spawn failed: {}", e.1)).await;
            return AttemptOutcome::Exited(None, e.1);
        }
    };
    append_log(
        st,
        &id,
        seq,
        "system",
        &format!("started pid {} on 127.0.0.1:{port}", spawned.pid),
    )
    .await;
    spawn_log_reader(
        st.clone(),
        id.clone(),
        seq.clone(),
        "stdout",
        spawned.child.stdout.take(),
    );
    spawn_log_reader(
        st.clone(),
        id.clone(),
        seq.clone(),
        "stderr",
        spawned.child.stderr.take(),
    );

    let stop_grace =
        Duration::from_millis(row["config_json"]["stop_grace_ms"].as_u64().unwrap_or(3000));
    let max_lifetime = row["config_json"]["max_lifetime_ms"]
        .as_u64()
        .map(Duration::from_millis);
    let started = tokio::time::Instant::now();
    let mut healthy_once = health.kind == "none";
    if healthy_once {
        transition(
            st,
            &id,
            owner_id,
            "running",
            ", started_at = ?",
            &[json!(now_rfc3339())],
            json!({"pid": spawned.pid, "health": "none"}),
        )
        .await;
    }
    let mut consecutive_failures: u32 = 0;
    let mut tick = tokio::time::interval(Duration::from_millis(health.interval_ms));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let outcome = loop {
        tokio::select! {
            status = spawned.child.wait() => {
                let code = status.ok().and_then(|s| s.code());
                break AttemptOutcome::Exited(code, format!("process exited with {}", code.map(|c| c.to_string()).unwrap_or_else(|| "signal".into())));
            }
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() {
                    // Graceful: SIGTERM the group, then SIGKILL.
                    #[cfg(unix)]
                    signal_group(spawned.pid, libc::SIGTERM);
                    #[cfg(not(unix))]
                    { let _ = spawned.child.start_kill(); }
                    match tokio::time::timeout(stop_grace, spawned.child.wait()).await {
                        Ok(_) => {}
                        Err(_) => {
                            #[cfg(unix)]
                            signal_group(spawned.pid, libc::SIGKILL);
                            let _ = spawned.child.kill().await;
                            let _ = spawned.child.wait().await;
                        }
                    }
                    break AttemptOutcome::Stopped;
                }
            }
            _ = tick.tick() => {
                if let Some(limit) = max_lifetime {
                    if started.elapsed() >= limit {
                        #[cfg(unix)]
                        signal_group(spawned.pid, libc::SIGTERM);
                        let _ = tokio::time::timeout(stop_grace, spawned.child.wait()).await;
                        #[cfg(unix)]
                        signal_group(spawned.pid, libc::SIGKILL);
                        let _ = spawned.child.kill().await;
                        let _ = spawned.child.wait().await;
                        break AttemptOutcome::LifetimeExceeded;
                    }
                }
                if health.kind != "none" {
                    let (ok, detail) = probe_health(health, port).await;
                    let now = now_rfc3339();
                    if ok {
                        consecutive_failures = 0;
                        let _ = execute(&st.pool,
                            "UPDATE service_instances SET health_status = 'healthy', health_detail_json = ?, last_health_at = ?, updated_at = ? WHERE id = ?",
                            &[json!(detail.to_string()), json!(now.clone()), json!(now), json!(id)]).await;
                        if !healthy_once {
                            healthy_once = true;
                            transition(st, &id, owner_id, "running",
                                ", started_at = ?", &[json!(now_rfc3339())],
                                json!({"pid": spawned.pid, "health": detail})).await;
                        }
                    } else {
                        consecutive_failures += 1;
                        let status = if consecutive_failures >= health.failure_threshold {
                            "unhealthy"
                        } else if healthy_once { "healthy" } else { "unknown" };
                        let _ = execute(&st.pool,
                            "UPDATE service_instances SET health_status = ?, health_detail_json = ?, last_health_at = ?, updated_at = ? WHERE id = ?",
                            &[json!(status), json!(detail.to_string()), json!(now.clone()), json!(now), json!(id)]).await;
                        if !healthy_once
                            && started.elapsed() >= Duration::from_millis(health.startup_grace_ms)
                        {
                            append_log(st, &id, seq, "system",
                                "startup health grace expired; terminating").await;
                            #[cfg(unix)]
                            signal_group(spawned.pid, libc::SIGTERM);
                            let _ = tokio::time::timeout(stop_grace, spawned.child.wait()).await;
                            #[cfg(unix)]
                            signal_group(spawned.pid, libc::SIGKILL);
                            let _ = spawned.child.kill().await;
                            let _ = spawned.child.wait().await;
                            break AttemptOutcome::Exited(None, "startup health check did not pass within startup_grace_ms".into());
                        }
                    }
                }
            }
        }
    };
    append_log(
        st,
        &id,
        seq,
        "system",
        &match &outcome {
            AttemptOutcome::Stopped => "stopped".to_string(),
            AttemptOutcome::Exited(code, msg) => format!("exited code={code:?} {msg}"),
            AttemptOutcome::LifetimeExceeded => "max_lifetime_ms exceeded; stopped".to_string(),
        },
    )
    .await;
    outcome
}

async fn supervise(
    st: AppState,
    id: String,
    owner_id: String,
    generation: i64,
    mut stop_rx: tokio::sync::watch::Receiver<bool>,
) {
    let max_seq: i64 = fetch_one(
        &st.pool,
        "SELECT COALESCE(MAX(seq), 0) AS m FROM service_logs WHERE service_instance_id = ?",
        &[json!(id)],
    )
    .await
    .ok()
    .flatten()
    .and_then(|r| r["m"].as_i64())
    .unwrap_or(0);
    let seq = Arc::new(AtomicI64::new(max_seq));
    loop {
        let Some(row) = fetch_one(
            &st.pool,
            "SELECT * FROM service_instances WHERE id = ?",
            &[json!(id)],
        )
        .await
        .ok()
        .flatten() else {
            break;
        };
        let health = HealthConfig::parse(&row["health_json"]).unwrap_or_default();
        let outcome = run_attempt(&st, &row, &owner_id, &health, &seq, &mut stop_rx).await;
        match outcome {
            AttemptOutcome::Stopped => {
                transition(
                    &st,
                    &id,
                    &owner_id,
                    "stopped",
                    ", pid = NULL, stopped_at = ?, health_status = 'unknown'",
                    &[json!(now_rfc3339())],
                    json!({"generation": generation}),
                )
                .await;
                break;
            }
            AttemptOutcome::LifetimeExceeded => {
                // Lifetime cap is a stop, not a crash: no restart.
                let _ = execute(&st.pool,
                    "UPDATE service_instances SET status = 'stopped', pid = NULL, stopped_at = ?, health_status = 'unknown', last_error = 'max_lifetime_ms exceeded', updated_at = ? WHERE id = ? AND status IN ('starting','running','stopping')",
                    &[json!(now_rfc3339()), json!(now_rfc3339()), json!(id)]).await;
                record_event(&st, &id, &owner_id, "lifetime_exceeded", json!({})).await;
                break;
            }
            AttemptOutcome::Exited(code, msg) => {
                let policy = row["restart_policy"]
                    .as_str()
                    .unwrap_or("never")
                    .to_string();
                let restart_count = row["restart_count"].as_i64().unwrap_or(0);
                let max_restarts = row["max_restarts"].as_i64().unwrap_or(0);
                let failed = code.map(|c| c != 0).unwrap_or(true);
                let should_restart = restart_count < max_restarts
                    && (policy == "always" || (policy == "on_failure" && failed));
                if should_restart && !*stop_rx.borrow() {
                    let backoff_ms = (250u64 << restart_count.min(5)).min(5000);
                    let _ = execute(&st.pool,
                        "UPDATE service_instances SET status = 'starting', pid = NULL, restart_count = restart_count + 1, health_status = 'unknown', last_error = ?, exit_code = ?, updated_at = ? WHERE id = ?",
                        &[json!(msg.clone()), json!(code), json!(now_rfc3339()), json!(id)]).await;
                    record_event(&st, &id, &owner_id, "auto_restart",
                        json!({"attempt": restart_count + 1, "backoff_ms": backoff_ms, "reason": msg})).await;
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {}
                        _ = stop_rx.changed() => {
                            if *stop_rx.borrow() {
                                let _ = execute(&st.pool,
                                    "UPDATE service_instances SET status = 'stopped', stopped_at = ?, updated_at = ? WHERE id = ?",
                                    &[json!(now_rfc3339()), json!(now_rfc3339()), json!(id)]).await;
                                break;
                            }
                        }
                    }
                    continue;
                }
                let _ = execute(&st.pool,
                    "UPDATE service_instances SET status = 'failed', pid = NULL, stopped_at = ?, health_status = 'unhealthy', last_error = ?, exit_code = ?, updated_at = ? WHERE id = ? AND status IN ('starting','running','stopping')",
                    &[json!(now_rfc3339()), json!(msg.clone()), json!(code), json!(now_rfc3339()), json!(id)]).await;
                record_event(
                    &st,
                    &id,
                    &owner_id,
                    "failed",
                    json!({"exit_code": code, "error": msg}),
                )
                .await;
                break;
            }
        }
    }
    if let Ok(mut registry) = st.services.lock() {
        if registry.get(&id).map(|l| l.generation) == Some(generation) {
            registry.remove(&id);
        }
    }
}

/// Reconcile durable state after a server restart: children are
/// not adopted, so anything last seen live becomes failed with
/// the reason recorded (port probe on next start catches an
/// orphan still holding the port).
pub async fn reconcile_on_startup(st: &AppState) {
    let rows = fetch_all(
        &st.pool,
        "SELECT id, owner_id, status, pid FROM service_instances WHERE status IN ('starting','running','stopping') AND deleted_at IS NULL",
        &[],
    )
    .await
    .unwrap_or_default();
    for row in rows {
        let id = row["id"].as_str().unwrap_or("").to_string();
        if st
            .services
            .lock()
            .map(|r| r.contains_key(&id))
            .unwrap_or(false)
        {
            continue;
        }
        let _ = execute(
            &st.pool,
            "UPDATE service_instances SET status = 'failed', pid = NULL, health_status = 'unknown', last_error = 'server restarted; service child not adopted', stopped_at = ?, updated_at = ? WHERE id = ?",
            &[json!(now_rfc3339()), json!(now_rfc3339()), json!(id)],
        )
        .await;
        record_event(
            st,
            &id,
            row["owner_id"].as_str().unwrap_or(""),
            "reconciled_after_restart",
            json!({"previous_status": row["status"], "previous_pid": row["pid"]}),
        )
        .await;
    }
}

// ---------- lifecycle endpoints ----------

async fn start_inner(st: &AppState, owner_id: &str, id: &str) -> Result<Value, ApiError> {
    let row = owned_row(st, owner_id, id).await?;
    let status = row["status"].as_str().unwrap_or("").to_string();
    if !can_transition(&status, "starting") {
        return Err(err(
            StatusCode::CONFLICT,
            format!(
                "service is {status}; cannot start (allowed actions: {})",
                allowed_actions(&status).join(", ")
            ),
        ));
    }
    // Package grant ceiling re-checked at every start (a package
    // removed after create must not keep starting).
    let resolved = ResolvedSource {
        source_json: row["source_json"].clone(),
        spec: spec_of(&row)?,
        source_text: String::new(),
        repo_id: row["source_json"]["repo_id"]
            .as_str()
            .unwrap_or("")
            .to_string(),
        args: json!({}),
    };
    enforce_package_grant_for_service(st, owner_id, &resolved).await?;
    let port = row["port"].as_i64().unwrap_or(0) as u16;
    if port == 0 || !port_free(port) {
        record_event(st, id, owner_id, "port_conflict", json!({"port": port})).await;
        return Err(err(
            StatusCode::CONFLICT,
            format!("port_conflict: port {port} is already in use on 127.0.0.1 (another process or an orphaned service child)"),
        ));
    }
    let generation = row["generation"].as_i64().unwrap_or(0) + 1;
    if !transition(st, id, owner_id, "starting",
        ", generation = ?, pid = NULL, health_status = 'unknown', last_error = NULL, exit_code = NULL",
        &[json!(generation)], json!({"port": port})).await
    {
        return Err(err(StatusCode::CONFLICT, "service state changed concurrently; retry"));
    }
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    if let Ok(mut registry) = st.services.lock() {
        registry.insert(
            id.to_string(),
            LiveService {
                generation,
                pid: None,
                stop: stop_tx,
            },
        );
    }
    tokio::spawn(supervise(
        st.clone(),
        id.to_string(),
        owner_id.to_string(),
        generation,
        stop_rx,
    ));
    let row = owned_row(st, owner_id, id).await?;
    Ok(instance_view(st, &row))
}

async fn stop_inner(st: &AppState, owner_id: &str, id: &str) -> Result<Value, ApiError> {
    let row = owned_row(st, owner_id, id).await?;
    let status = row["status"].as_str().unwrap_or("").to_string();
    if !matches!(status.as_str(), "running" | "starting") {
        return Err(err(
            StatusCode::CONFLICT,
            format!(
                "service is {status}; cannot stop (allowed actions: {})",
                allowed_actions(&status).join(", ")
            ),
        ));
    }
    transition(st, id, owner_id, "stopping", "", &[], json!({})).await;
    let stop_tx = st
        .services
        .lock()
        .ok()
        .and_then(|r| r.get(id).map(|l| l.stop.clone()));
    match stop_tx {
        Some(tx) => {
            let _ = tx.send(true);
        }
        None => {
            // No live supervisor (e.g. reconciled): settle durably.
            let _ = execute(&st.pool,
                "UPDATE service_instances SET status = 'stopped', pid = NULL, stopped_at = ?, health_status = 'unknown', updated_at = ? WHERE id = ?",
                &[json!(now_rfc3339()), json!(now_rfc3339()), json!(id)]).await;
            record_event(st, id, owner_id, "stopped_without_supervisor", json!({})).await;
        }
    }
    // Wait briefly for the supervisor to settle so callers see a
    // terminal state; a slow graceful stop still returns stopping.
    for _ in 0..100 {
        let row = owned_row(st, owner_id, id).await?;
        if row["status"].as_str() != Some("stopping") {
            return Ok(instance_view(st, &row));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let row = owned_row(st, owner_id, id).await?;
    Ok(instance_view(st, &row))
}

/// POST /api/v1/services/{id}/start
pub async fn start_service(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    Ok(Json(start_inner(&st, &owner_id, &id).await?).into_response())
}

/// POST /api/v1/services/{id}/stop — SIGTERM group, grace, SIGKILL.
pub async fn stop_service(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    Ok(Json(stop_inner(&st, &owner_id, &id).await?).into_response())
}

/// POST /api/v1/services/{id}/restart — stop (if live) then
/// start on the same allocated port; restart_count increments.
pub async fn restart_service(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let row = owned_row(&st, &owner_id, &id).await?;
    let status = row["status"].as_str().unwrap_or("");
    if matches!(status, "running" | "starting") {
        stop_inner(&st, &owner_id, &id).await?;
        // Supervisor removal frees the registry slot.
        for _ in 0..100 {
            if !st
                .services
                .lock()
                .map(|r| r.contains_key(&id))
                .unwrap_or(false)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    } else if !matches!(status, "created" | "stopped" | "failed") {
        return Err(err(
            StatusCode::CONFLICT,
            format!("service is {status}; cannot restart"),
        ));
    }
    let _ = execute(&st.pool,
        "UPDATE service_instances SET restart_count = restart_count + 1, updated_at = ? WHERE id = ?",
        &[json!(now_rfc3339()), json!(id)]).await;
    record_event(&st, &id, &owner_id, "manual_restart", json!({})).await;
    Ok(Json(start_inner(&st, &owner_id, &id).await?).into_response())
}

/// GET /api/v1/services/{id}/logs?tail=200&after_seq=N — bounded
/// captured stdout/stderr/system lines, newest last.
pub async fn service_logs(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    owned_row(&st, &owner_id, &id).await?;
    let tail: i64 = q
        .get("tail")
        .and_then(|v| v.parse().ok())
        .unwrap_or(200)
        .clamp(1, MAX_LOG_LINES);
    let after: i64 = q.get("after_seq").and_then(|v| v.parse().ok()).unwrap_or(0);
    let rows = fetch_all(&st.pool,
        "SELECT seq, stream, line, created_at FROM service_logs WHERE service_instance_id = ? AND seq > ? ORDER BY seq DESC LIMIT ?",
        &[json!(id), json!(after), json!(tail)]).await?;
    let mut items = rows;
    items.reverse();
    let next_seq = items
        .last()
        .and_then(|r| r["seq"].as_i64())
        .unwrap_or(after);
    Ok(Json(json!({
        "items": items, "next_seq": next_seq,
        "retention_lines": MAX_LOG_LINES,
        "note": "log capture is bounded: only the newest lines are retained",
    }))
    .into_response())
}

/// GET /api/v1/services/{id}/health — stored health plus a live
/// probe when running.
pub async fn service_health(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let row = owned_row(&st, &owner_id, &id).await?;
    let cfg = HealthConfig::parse(&row["health_json"]).unwrap_or_default();
    let port = row["port"].as_i64().unwrap_or(0) as u16;
    let live_probe = if matches!(row["status"].as_str(), Some("running" | "starting")) && port > 0 {
        let (ok, detail) = probe_health(&cfg, port).await;
        Some(json!({"ok": ok, "detail": detail, "probed_at": now_rfc3339()}))
    } else {
        None
    };
    Ok(Json(json!({
        "id": id, "status": row["status"],
        "health_status": row["health_status"],
        "health": row["health_json"],
        "health_detail": row["health_detail_json"],
        "last_health_at": row["last_health_at"],
        "live_probe": live_probe,
    }))
    .into_response())
}

/// GET /api/v1/services/{id}/ports — allocation + live probe.
pub async fn service_ports(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let row = owned_row(&st, &owner_id, &id).await?;
    let port = row["port"].as_i64().unwrap_or(0) as u16;
    Ok(Json(json!({
        "id": id,
        "ports": [{
            "port": port, "host": "127.0.0.1", "protocol": "tcp",
            "url": format!("http://127.0.0.1:{port}/"),
            "allocated": true,
            "listening_probe_free": port_free(port),
            "status": row["status"],
        }],
        "allocation_range": {"lo": port_range().0, "hi": port_range().1},
        "note": "port is held across stop/restart and freed on delete; \
                 listening_probe_free=true while running means the child is not bound (yet/anymore)",
    })).into_response())
}

/// GET /api/v1/services/{id}/events — durable lifecycle audit.
pub async fn service_events(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    owned_row(&st, &owner_id, &id).await?;
    let rows = fetch_all(&st.pool,
        "SELECT kind, detail_json, created_at FROM service_events WHERE service_instance_id = ? ORDER BY created_at DESC LIMIT 200",
        &[json!(id)]).await?;
    Ok(Json(json!({"items": rows})).into_response())
}

// ---------- artifact preview (local-only) ----------

fn require_loopback(peer: Option<Extension<ConnectInfo<SocketAddr>>>) -> Result<(), ApiError> {
    // When connection info is present (real server), only a
    // loopback peer may preview artifacts — even with a valid
    // API key. In-process callers (tests) have no peer.
    if let Some(Extension(ConnectInfo(addr))) = peer {
        if !addr.ip().is_loopback() {
            return Err(err(
                StatusCode::FORBIDDEN,
                "artifact preview is local-only (loopback peer required)",
            ));
        }
    }
    Ok(())
}

fn list_artifacts(root: &FsPath) -> Vec<Value> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if out.len() >= MAX_ARTIFACT_LIST {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            // Never follow symlinks in the listing.
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                let rel = path
                    .strip_prefix(root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push(json!({
                    "path": rel, "bytes": meta.len(),
                    "content_type": content_type_for(&path).0,
                }));
                if out.len() >= MAX_ARTIFACT_LIST {
                    break;
                }
            }
        }
    }
    out.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    out
}

/// GET /api/v1/services/{id}/artifacts
pub async fn service_artifacts(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    require_loopback(peer)?;
    let row = owned_row(&st, &owner_id, &id).await?;
    let root = PathBuf::from(row["artifact_dir"].as_str().unwrap_or(""));
    std::fs::create_dir_all(&root).ok();
    Ok(Json(json!({
        "id": id, "artifact_dir": row["artifact_dir"],
        "items": list_artifacts(&root),
        "preview_path": format!("/api/v1/services/{id}/preview/"),
        "note": "local-only preview; symlinks are not listed or served",
    }))
    .into_response())
}

/// GET /api/v1/services/{id}/preview/{*path}
pub async fn service_preview(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    Path((id, path)): Path<(String, String)>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    require_loopback(peer)?;
    let row = owned_row(&st, &owner_id, &id).await?;
    let root = PathBuf::from(row["artifact_dir"].as_str().unwrap_or(""));
    std::fs::create_dir_all(&root).ok();
    let file = resolve_preview_path(&root, &path)?;
    let meta = std::fs::metadata(&file).map_err(|_| not_found("artifact"))?;
    if meta.len() > MAX_PREVIEW_BYTES {
        return Err(err(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("artifact exceeds preview cap of {MAX_PREVIEW_BYTES} bytes"),
        ));
    }
    let bytes =
        std::fs::read(&file).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let (mime, inline) = content_type_for(&file);
    let filename = file
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("artifact")
        .replace('"', "");
    let disposition = if inline {
        format!("inline; filename=\"{filename}\"")
    } else {
        format!("attachment; filename=\"{filename}\"")
    };
    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, mime.to_string()),
            (header::CONTENT_DISPOSITION, disposition),
            (header::HeaderName::from_static("x-content-type-options"), "nosniff".to_string()),
            (header::HeaderName::from_static("content-security-policy"),
             "sandbox; default-src 'none'; img-src 'self' data:; style-src 'unsafe-inline'; script-src 'unsafe-inline'".to_string()),
            (header::CACHE_CONTROL, "no-store".to_string()),
        ],
        bytes,
    )
        .into_response())
}

/// GET /api/v1/services/{id}/preview (index)
pub async fn service_preview_index(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    Path(id): Path<String>,
) -> ApiResult {
    service_preview(State(st), identity, peer, Path((id, String::new()))).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifecycle_state_machine() {
        assert!(can_transition("created", "starting"));
        assert!(can_transition("starting", "running"));
        assert!(can_transition("running", "stopping"));
        assert!(can_transition("stopping", "stopped"));
        assert!(can_transition("stopped", "starting"));
        assert!(can_transition("failed", "starting"));
        assert!(!can_transition("running", "removed"));
        assert!(!can_transition("created", "running"));
        assert!(!can_transition("removed", "starting"));
        assert_eq!(allowed_actions("running"), vec!["stop", "restart"]);
    }

    #[test]
    fn health_config_validation() {
        let cfg = HealthConfig::parse(&json!({"type": "tcp"})).unwrap();
        assert_eq!(cfg.kind, "tcp");
        assert!(HealthConfig::parse(&json!({"type": "udp"})).is_err());
        assert!(HealthConfig::parse(&json!({"path": "../etc"})).is_err());
        assert!(HealthConfig::parse(&json!({"interval_ms": 1})).is_err());
        let cfg = HealthConfig::parse(&json!({"expect_status": [200, 204]})).unwrap();
        assert!(cfg.status_ok(204));
        assert!(!cfg.status_ok(201));
        // Stored JSON round-trips (expect_status: null included).
        let cfg = HealthConfig::parse(&json!({"type": "http", "path": "/healthz",
            "interval_ms": 200, "timeout_ms": 200, "startup_grace_ms": 1500,
            "failure_threshold": 3, "expect_status": null}))
        .unwrap();
        assert_eq!(cfg.startup_grace_ms, 1500);
        assert_eq!(cfg.interval_ms, 200);
        assert!(HealthConfig::default().status_ok(302));
        assert!(!HealthConfig::default().status_ok(500));
    }

    #[test]
    fn port_range_parsing() {
        assert_eq!(parse_port_range(None), (18100, 18299));
        assert_eq!(parse_port_range(Some("19000-19010")), (19000, 19010));
        assert_eq!(parse_port_range(Some("80-90")), (18100, 18299));
        assert_eq!(parse_port_range(Some("junk")), (18100, 18299));
        assert!(validate_requested_port(80).is_err());
        assert_eq!(validate_requested_port(8080).unwrap(), 8080);
    }

    #[test]
    fn preview_path_safety() {
        let dir = std::env::temp_dir().join(format!("raxor-r6-preview-{}", new_id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("index.html"), "<h1>hi</h1>").unwrap();
        std::fs::write(dir.join("sub/app.js"), "1").unwrap();
        assert!(resolve_preview_path(&dir, "").is_ok());
        assert!(resolve_preview_path(&dir, "sub/app.js").is_ok());
        assert!(resolve_preview_path(&dir, "../secret").is_err());
        assert!(resolve_preview_path(&dir, "%2e%2e/secret").is_err());
        assert!(resolve_preview_path(&dir, "sub/../../secret").is_err());
        assert!(resolve_preview_path(&dir, "missing.txt").is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc/passwd", dir.join("escape")).unwrap();
            assert!(resolve_preview_path(&dir, "escape").is_err());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn content_types_and_log_truncation() {
        assert_eq!(
            content_type_for(FsPath::new("a.html")).0,
            "text/html; charset=utf-8"
        );
        assert!(content_type_for(FsPath::new("a.html")).1);
        assert!(!content_type_for(FsPath::new("a.exe")).1);
        assert_eq!(
            content_type_for(FsPath::new("a.exe")).0,
            "application/octet-stream"
        );
        let long = "x".repeat(MAX_LOG_LINE_CHARS + 100);
        assert!(truncate_log_line(&long).ends_with("[truncated]"));
        assert_eq!(truncate_log_line("short"), "short");
    }
}
