//! Git handler registry + script handler execution
//! (docs/HANDLER-REGISTRY.md).
//!
//! Repos are cloned into the lake cache; discovery reads a
//! candidate commit via `ls-tree`/`show` without checking it out.
//! Nothing activates until the owner confirms the pending diff
//! (the system-owned local registry in `lake/handlers-repo` is the
//! one exception: it is ours, auto-confirmed, and explicit
//! merge/commit actions there activate directly). Confirmed handler
//! entries are snapshotted into `handler_entries` (spec + source),
//! so template pins execute exact stored source regardless of
//! later syncs, merges, or archival. Archiving a repo removes its
//! handlers from the current registry (new templates cannot pin
//! them) but pinned execution still runs from the stored snapshot
//! with provenance — archival is not a kill switch for published
//! revisions.
//!
//! Script execution (honest limits): env is cleared to an
//! allowlist, cwd is the bound workspace only when the handler
//! declares workspace read/write (otherwise an isolated temp dir),
//! timeout and output caps are enforced by killing the child, and
//! mutating/workspace-write/external handlers cross a durable
//! approval gate first. Declared network/workspace permissions are
//! enforced under a sandboxed executor backend (RSI R4,
//! docs/SANDBOX.md) and recorded-only under the explicit
//! backend=none; proxy env vars are stripped when egress is denied.
use crate::auth::AuthIdentity;
use crate::db::{fetch_all, fetch_one};
use crate::routes::{err, not_found, ApiError, ApiResult};
use crate::workflows::{gate, owner, Claim, GateWait};
use crate::AppState;
use axum::{
    extract::{Extension, Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use raxor_core::{new_id, now_rfc3339};
use raxor_workflow::script_handler::{
    draft_handler_dir, handler_key_for_path, parse_handler_toml, parse_secret_env_ref,
    parse_toml_subset, render_handler_toml, source_hash, validate_against_schema,
    HandlerPermissions, ScriptHandlerSpec, ScriptLanguage, WorkspacePermission, MAX_SOURCE_BYTES,
};
use raxor_workflow::template::{
    handler_registry, EffectClass, HandlerPin, RegisteredHandler, TemplateDefinition,
    TemplateTransition,
};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path as FsPath, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

pub const LOCAL_REPO_ID: &str = "local";
pub const SYSTEM_OWNER: &str = "system";
const GIT_TIMEOUT: Duration = Duration::from_secs(120);
const GIT_SHORT_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_HANDLERS_PER_REPO: usize = 500;
const MAX_REPO_FILES: usize = 10_000;
const APPROVAL_WAIT: Duration = Duration::from_secs(3600);

// ---------- git ----------

pub struct GitOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Run git with terminal prompts disabled and dangerous transports
/// (ext::/fd::) refused at the git level too. Never a shell.
pub(crate) async fn git(
    dir: Option<&FsPath>,
    args: &[&str],
    timeout: Duration,
) -> Result<GitOutput, String> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.arg("-c")
        .arg("protocol.ext.allow=never")
        .arg("-c")
        .arg("protocol.fd.allow=never")
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(dir) = dir {
        cmd.current_dir(dir);
    }
    let out = tokio::time::timeout(timeout, cmd.output())
        .await
        .map_err(|_| format!("git {} timed out", args.first().copied().unwrap_or("")))?
        .map_err(|e| format!("git spawn failed: {e}"))?;
    if out.stdout.len() > 32 * 1024 * 1024 {
        return Err("git output exceeds 32MiB cap".into());
    }
    Ok(GitOutput {
        success: out.status.success(),
        stdout: String::from_utf8_lossy(&out.stdout).to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
    })
}

async fn git_ok(dir: Option<&FsPath>, args: &[&str]) -> Result<String, String> {
    let out = git(dir, args, GIT_SHORT_TIMEOUT).await?;
    if out.success {
        Ok(out.stdout.trim().to_string())
    } else {
        Err(format!(
            "git {} failed: {}",
            args.join(" "),
            truncate(&out.stderr, 1000)
        ))
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(max).collect::<String>())
    }
}

/// Validate a clone source / remote URL. Local paths and
/// https/http/git/ssh/file URLs plus scp-like `git@host:path` are
/// allowed; option-like sources and ext::/fd:: transports are not.
pub fn validate_git_source(source: &str) -> Result<(), String> {
    let source = source.trim();
    if source.is_empty() || source.len() > 2048 {
        return Err("source is required (max 2048 chars)".into());
    }
    if source.starts_with('-') {
        return Err("source must not start with '-'".into());
    }
    if source.chars().any(|c| c.is_control()) {
        return Err("source must not contain control characters".into());
    }
    let lower = source.to_lowercase();
    if lower.starts_with("ext::") || lower.starts_with("fd::") {
        return Err("ext::/fd:: git transports are not allowed".into());
    }
    if let Some((scheme, _)) = source.split_once("://") {
        if !matches!(scheme, "https" | "http" | "git" | "ssh" | "file") {
            return Err(format!("git URL scheme {scheme:?} is not allowed"));
        }
    }
    Ok(())
}

pub fn validate_branch(branch: &str) -> Result<(), String> {
    let valid = !branch.is_empty()
        && branch.len() <= 200
        && !branch.starts_with('-')
        && !branch.starts_with('.')
        && !branch.contains("..")
        && !branch.ends_with(".lock")
        && !branch.ends_with('/')
        && branch
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'));
    if valid {
        Ok(())
    } else {
        Err(format!("branch {branch:?} is invalid"))
    }
}

/// Normalize a git source for storage/clone/sync. Local paths
/// (absolute, `./`, `../`, `~/`) and `file://` URLs become the
/// canonical absolute path when they exist, so a later `sync`
/// fetches from the same local repo with no network and no
/// dependence on the server's cwd. Remote URLs pass through.
pub fn normalize_git_source(source: &str) -> String {
    let source = source.trim();
    let local: Option<String> = if let Some(rest) = source.strip_prefix("file://") {
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        Some(percent_decode(rest))
    } else if source.starts_with('/')
        || source.starts_with("./")
        || source.starts_with("../")
        || source == "~"
        || source.starts_with("~/")
    {
        Some(source.to_string())
    } else if !source.contains("://")
        && !source.contains(':')
        && std::path::Path::new(source).exists()
    {
        // Bare relative path that exists from the server cwd.
        Some(source.to_string())
    } else {
        None
    };
    let Some(local) = local else {
        return source.to_string();
    };
    let expanded = if let Some(rest) = local.strip_prefix("~/") {
        std::env::var("HOME")
            .map(|h| format!("{h}/{rest}"))
            .unwrap_or(local.clone())
    } else {
        local
    };
    match std::fs::canonicalize(&expanded) {
        Ok(canon) => canon.to_string_lossy().to_string(),
        Err(_) => expanded,
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && (bytes[i + 1] as char).is_ascii_hexdigit()
            && (bytes[i + 2] as char).is_ascii_hexdigit()
        {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("0");
            out.push(u8::from_str_radix(hex, 16).unwrap_or(b'%'));
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

/// True when `source` names a local path / `file://` repo (no
/// network involved in clone/fetch).
pub fn is_local_git_source(source: &str) -> bool {
    let n = normalize_git_source(source);
    n.starts_with('/')
}

/// Non-secret endpoint vars passed to every handler subprocess
/// when present in the server environment (media/proxy base
/// URLs). Values are URLs, never credentials; credential vars
/// must be declared via `permissions.secret_env`.
pub const HANDLER_ENV_ALLOWLIST: &[&str] = &[
    "MEDIA_BASE_URL",
    "RAXOR_MEDIA_BASE_URL",
    "RAXOR_PROXY_BASE_URL",
    "UNSLOTH_BASE_URL",
    "LLM_BASE_URL",
];

/// Server vars a handler may never receive, even if declared:
/// the upstream (Unsloth) token and RAXOR's own admin/bootstrap
/// credentials stay server-side. Handlers that call the proxy
/// get the RAXOR proxy key via an explicit secret ref instead
/// (e.g. `RAXOR_KEY=env:RAXOR_PROXY_KEY`, or `UNSLOTH_API_KEY`
/// set to the RAXOR key) — never `UNSLOTH_TOKEN`.
pub fn handler_env_denied(name: &str) -> bool {
    matches!(
        name,
        "UNSLOTH_TOKEN"
            | "RAXOR_LLM_PROXY_KEY"
            | "RAXOR_ADMIN_API_KEY"
            | "RAXOR_API_KEYS"
            | "ACP_TUNNEL_TOKEN"
    ) || name.starts_with("RAXOR_LLM_PROXY_KEY_")
}

/// Build the declared handler environment from a lookup (server
/// env in production). Returns (env, secret values to redact).
/// Dry runs receive none of it. A declared secret ref whose
/// server var is missing/empty, or any denied var, fails closed
/// naming the variable only — values are never in the error.
pub type HandlerEnv = (Vec<(String, String)>, Vec<String>);

pub fn build_handler_env(
    spec: &ScriptHandlerSpec,
    dry_run: bool,
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<HandlerEnv, String> {
    let mut env: Vec<(String, String)> = Vec::new();
    let mut secrets: Vec<String> = Vec::new();
    if dry_run {
        return Ok((env, secrets));
    }
    for name in HANDLER_ENV_ALLOWLIST {
        if let Some(value) = lookup(name).filter(|v| !v.is_empty()) {
            env.push((name.to_string(), value));
        }
    }
    for name in &spec.permissions.env {
        if handler_env_denied(name) {
            return Err(format!(
                "handler {} declares denied env var {name}; upstream/admin \
                 credentials never reach handler subprocesses (declare a \
                 secret_env ref to the RAXOR proxy key instead)",
                spec.handler_key
            ));
        }
        if let Some(value) = lookup(name) {
            if !env.iter().any(|(k, _)| k == name) {
                env.push((name.clone(), value));
            }
        }
    }
    for entry in &spec.permissions.secret_env {
        let (child, server) = parse_secret_env_ref(entry)
            .map_err(|e| format!("handler {}: {e}", spec.handler_key))?;
        if handler_env_denied(&server) || handler_env_denied(&child) {
            return Err(format!(
                "handler {} secret_env ref {entry:?} names a denied var; \
                 the Unsloth/upstream token stays server-side — pass the \
                 RAXOR proxy key (e.g. RAXOR_KEY=env:RAXOR_PROXY_KEY)",
                spec.handler_key
            ));
        }
        let value = lookup(&server).filter(|v| !v.is_empty()).ok_or_else(|| {
            format!(
                "handler {} requires secret env var {server} (ref {entry:?}), \
                 which is not set in the server environment",
                spec.handler_key
            )
        })?;
        secrets.push(value.clone());
        env.retain(|(k, _)| k != &child);
        env.push((child, value));
    }
    Ok((env, secrets))
}

/// Replace every secret value occurrence with `[redacted]`.
pub fn redact_secrets(text: &str, secrets: &[String]) -> String {
    let mut out = text.to_string();
    for secret in secrets {
        if secret.len() >= 4 {
            out = out.replace(secret.as_str(), "[redacted]");
        }
    }
    out
}

/// `publish=false` must never park on the approval gate: a
/// publish handler/transition receiving `publish: false` is a
/// no-op by contract, so gating it would stall a run that
/// publishes nothing. `publish=true` (or absent) gates as usual.
pub fn publish_disabled_no_gate(handler_key: &str, transition_key: &str, input: &Value) -> bool {
    input.get("publish").and_then(|v| v.as_bool()) == Some(false)
        && (handler_key
            .split(['.', '_', '-'])
            .any(|seg| seg == "publish")
            || transition_key
                .split(['.', '_', '-'])
                .any(|seg| seg == "publish"))
}

// ---------- discovery ----------

#[derive(Debug, Clone)]
pub struct DiscoveredHandler {
    pub spec: ScriptHandlerSpec,
    pub source_text: String,
    pub handler_toml: String,
    pub readme: Option<String>,
    pub source_hash: String,
}

impl DiscoveredHandler {
    fn summary(&self, repo_id: &str, repo_name: &str, commit: &str) -> Value {
        let mut item = handler_item_json(&self.spec, repo_id, repo_name, commit, &self.source_hash);
        if let Some(obj) = item.as_object_mut() {
            // Pending-diff review needs the actual source before
            // confirm (capped like the detail endpoint).
            obj.insert(
                "source".into(),
                json!(truncate(&self.source_text, 64 * 1024)),
            );
            obj.insert("readme".into(), json!(self.readme));
        }
        item
    }
}

/// Discover + validate every handler at `commit` in the clone at
/// `dir`, reading blobs via `git show` (no checkout). All spec
/// errors are collected; any error fails the whole discovery so a
/// sync never partially activates.
pub async fn discover_handlers(
    dir: &FsPath,
    commit: &str,
) -> Result<Vec<DiscoveredHandler>, Vec<String>> {
    let listing = git_ok(Some(dir), &["ls-tree", "-r", "--name-only", commit])
        .await
        .map_err(|e| vec![e])?;
    let files: Vec<String> = listing
        .lines()
        .map(str::to_string)
        .filter(|l| !l.is_empty())
        .collect();
    if files.len() > MAX_REPO_FILES {
        return Err(vec![format!(
            "repo has {} files at {commit}; cap is {MAX_REPO_FILES}",
            files.len()
        )]);
    }
    let file_set: HashSet<&str> = files.iter().map(|s| s.as_str()).collect();
    let mut errors: Vec<String> = Vec::new();
    // Optional central registry.toml: discovery metadata only.
    if file_set.contains("registry.toml") {
        match show_file(dir, commit, "registry.toml").await {
            Ok(text) => {
                if let Err(e) = parse_toml_subset(&text) {
                    errors.append(
                        &mut e
                            .into_iter()
                            .map(|m| format!("registry.toml: {m}"))
                            .collect(),
                    );
                }
            }
            Err(e) => errors.push(e),
        }
    }
    let mut handler_dirs: Vec<String> = Vec::new();
    for file in &files {
        if let Some(dir_path) = file.strip_suffix("/handler.toml") {
            if dir_path.starts_with("handlers/") {
                handler_dirs.push(dir_path.to_string());
            }
        } else if file == "handlers/handler.toml" {
            errors.push(
                "handlers/handler.toml: handlers need handlers/<namespace>/<name>/handler.toml"
                    .into(),
            );
        }
    }
    handler_dirs.sort();
    if handler_dirs.len() > MAX_HANDLERS_PER_REPO {
        errors.push(format!(
            "repo declares {} handlers; cap is {MAX_HANDLERS_PER_REPO}",
            handler_dirs.len()
        ));
    }
    let mut discovered = Vec::new();
    let mut seen_keys: HashMap<String, String> = HashMap::new();
    for handler_dir in &handler_dirs {
        if let Err(e) = handler_key_for_path(handler_dir) {
            errors.push(e);
            continue;
        }
        let toml_text = match show_file(dir, commit, &format!("{handler_dir}/handler.toml")).await {
            Ok(t) => t,
            Err(e) => {
                errors.push(e);
                continue;
            }
        };
        let spec = match parse_handler_toml(&toml_text, handler_dir) {
            Ok(s) => s,
            Err(errs) => {
                errors.extend(
                    errs.into_iter()
                        .map(|m| format!("{handler_dir}/handler.toml: {m}")),
                );
                continue;
            }
        };
        if let Some(prev) = seen_keys.get(&spec.handler_key) {
            errors.push(format!(
                "duplicate handler key {} at {prev} and {handler_dir}",
                spec.handler_key
            ));
            continue;
        }
        seen_keys.insert(spec.handler_key.clone(), handler_dir.clone());
        let entry_path = format!("{handler_dir}/{}", spec.entry);
        if !file_set.contains(entry_path.as_str()) {
            errors.push(format!(
                "{handler_dir}: entry file {} is missing",
                spec.entry
            ));
            continue;
        }
        let source_text = match show_file(dir, commit, &entry_path).await {
            Ok(t) => t,
            Err(e) => {
                errors.push(e);
                continue;
            }
        };
        if source_text.len() > MAX_SOURCE_BYTES {
            errors.push(format!(
                "{entry_path}: source exceeds {MAX_SOURCE_BYTES} bytes"
            ));
            continue;
        }
        let readme = if file_set.contains(format!("{handler_dir}/README.md").as_str()) {
            show_file(dir, commit, &format!("{handler_dir}/README.md"))
                .await
                .ok()
                .map(|t| truncate(&t, 64 * 1024))
        } else {
            None
        };
        let hash = source_hash(&source_text, &toml_text);
        discovered.push(DiscoveredHandler {
            spec,
            source_text,
            handler_toml: toml_text,
            readme,
            source_hash: hash,
        });
    }
    if errors.is_empty() {
        Ok(discovered)
    } else {
        Err(errors)
    }
}

async fn show_file(dir: &FsPath, commit: &str, path: &str) -> Result<String, String> {
    let spec = format!("{commit}:{path}");
    let out = git(Some(dir), &["show", &spec], GIT_SHORT_TIMEOUT).await?;
    if out.success {
        Ok(out.stdout)
    } else {
        Err(format!(
            "git show {spec} failed: {}",
            truncate(&out.stderr, 500)
        ))
    }
}

async fn list_tree_files(dir: &FsPath, commit: &str, prefix: &str) -> Vec<String> {
    let mut args = vec!["ls-tree", "-r", "--name-only", commit];
    if !prefix.is_empty() {
        args.push("--");
        args.push(prefix);
    }
    let out = git_ok(Some(dir), &args).await.unwrap_or_default();
    out.lines()
        .map(str::to_string)
        .filter(|l| !l.is_empty())
        .collect()
}

// ---------- views ----------

fn handler_item_json(
    spec: &ScriptHandlerSpec,
    repo_id: &str,
    repo_name: &str,
    commit: &str,
    hash: &str,
) -> Value {
    json!({
        "handler_key": spec.handler_key,
        "schema_version": spec.schema_version,
        "input_schema": spec.input_schema,
        "output_schema": spec.output_schema,
        "effect_class": spec.effect_class,
        "supports_cancel": true,
        "retryable_error_classes": spec.retryable_error_classes,
        "version": spec.version,
        "language": spec.language,
        "namespace": spec.namespace,
        "name": spec.name,
        "description": spec.description,
        "repo_id": repo_id,
        "repo_name": repo_name,
        "commit_sha": commit,
        "source_hash": hash,
        "path": spec.path,
        "mutating": spec.mutating,
        "permissions": spec.permissions,
        "tags": spec.tags,
        "timeout_ms": spec.timeout_ms,
        "max_output_bytes": spec.max_output_bytes,
        "entry": spec.entry,
        "handler_pin": {
            "registry_id": repo_id,
            "version": spec.version,
            "commit_sha": commit,
            "source_hash": hash,
        },
    })
}

fn entry_spec(row: &Value) -> Option<ScriptHandlerSpec> {
    serde_json::from_value(row["spec_json"].clone()).ok()
}

/// Stored spec for a transition's exact handler pin (Wave B dry-run
/// gating reads effect/mutating/network/workspace from the pinned
/// entry, never from whatever a later registry sync made current).
pub(crate) async fn pinned_script_spec(
    st: &AppState,
    owner_id: &str,
    transition: &TemplateTransition,
) -> Option<ScriptHandlerSpec> {
    let pin = transition.handler_pin.as_ref()?;
    let entry = fetch_one(
        &st.pool,
        "SELECT * FROM handler_entries WHERE repo_id = ? AND handler_key = ? \
         AND commit_sha = ? AND source_hash = ? \
         AND (owner_id = ? OR owner_id = 'system')",
        &[
            json!(pin.registry_id),
            json!(transition.handler_key),
            json!(pin.commit_sha),
            json!(pin.source_hash),
            json!(owner_id),
        ],
    )
    .await
    .ok()
    .flatten()?;
    entry_spec(&entry)
}

fn entry_item_json(row: &Value, repo_name: &str) -> Value {
    match entry_spec(row) {
        Some(spec) => handler_item_json(
            &spec,
            row["repo_id"].as_str().unwrap_or(""),
            repo_name,
            row["commit_sha"].as_str().unwrap_or(""),
            row["source_hash"].as_str().unwrap_or(""),
        ),
        None => json!({
            "handler_key": row["handler_key"],
            "repo_id": row["repo_id"],
            "commit_sha": row["commit_sha"],
            "source_hash": row["source_hash"],
        }),
    }
}

fn registered_from_entry(row: &Value) -> Option<RegisteredHandler> {
    let spec = entry_spec(row)?;
    Some(RegisteredHandler {
        pin: Some(HandlerPin {
            registry_id: row["repo_id"].as_str()?.to_string(),
            version: spec.version.clone(),
            commit_sha: row["commit_sha"].as_str()?.to_string(),
            source_hash: row["source_hash"].as_str()?.to_string(),
        }),
        mutating: spec.mutating,
        name: spec.name.clone(),
        description: spec.description.clone(),
        tags: spec.tags.clone(),
        workspace_permission: spec.permissions.workspace.as_str().to_string(),
        network: spec.permissions.network,
        spec: spec.handler_spec(),
    })
}

/// Current script handlers for an owner: entries at each repo's
/// current_commit for non-archived repos (own + system local).
pub async fn current_entries(st: &AppState, owner_id: &str) -> anyhow::Result<Vec<Value>> {
    fetch_all(
        &st.pool,
        "SELECT e.*, r.name AS repo_name FROM handler_entries e \
         JOIN handler_repos r ON r.id = e.repo_id \
         WHERE (e.owner_id = ? OR e.owner_id = 'system') \
         AND r.status != 'archived' AND r.current_commit IS NOT NULL \
         AND e.commit_sha = r.current_commit \
         ORDER BY e.handler_key",
        &[json!(owner_id)],
    )
    .await
}

/// All stored entries (current + historical + archived) — run
/// creation validates pins against these so published revisions
/// keep running after syncs/archival.
pub async fn all_entries(st: &AppState, owner_id: &str) -> anyhow::Result<Vec<Value>> {
    fetch_all(
        &st.pool,
        "SELECT e.*, r.name AS repo_name FROM handler_entries e \
         JOIN handler_repos r ON r.id = e.repo_id \
         WHERE (e.owner_id = ? OR e.owner_id = 'system') \
         ORDER BY e.handler_key, e.created_at",
        &[json!(owner_id)],
    )
    .await
}

pub async fn current_registered(
    st: &AppState,
    owner_id: &str,
) -> Result<Vec<RegisteredHandler>, ApiError> {
    Ok(current_entries(st, owner_id)
        .await?
        .iter()
        .filter_map(registered_from_entry)
        .collect())
}

pub async fn all_registered(
    st: &AppState,
    owner_id: &str,
) -> Result<Vec<RegisteredHandler>, ApiError> {
    Ok(all_entries(st, owner_id)
        .await?
        .iter()
        .filter_map(registered_from_entry)
        .collect())
}

/// Auto-pin script transitions from the current registry (authoring
/// save paths). Explicit pins were already validated against the
/// current entries by the lenient parse; a missing pin is filled
/// from the unique current entry, ambiguity is an error.
pub fn auto_pin(
    def: &mut TemplateDefinition,
    current: &[RegisteredHandler],
) -> Result<(), ApiError> {
    for t in &mut def.transitions {
        if t.handler_pin.is_some()
            || raxor_workflow::template::lookup_handler(&t.handler_key, t.handler_schema_version)
                .is_some()
        {
            continue;
        }
        let pins: Vec<&HandlerPin> = current
            .iter()
            .filter(|h| {
                h.spec.handler_key == t.handler_key
                    && h.spec.schema_version == t.handler_schema_version
            })
            .filter_map(|h| h.pin.as_ref())
            .collect();
        match pins.as_slice() {
            [pin] => t.handler_pin = Some((*pin).clone()),
            [] => {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "script handler {} is not in the current registry",
                        t.handler_key
                    ),
                ))
            }
            _ => {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "script handler {} exists in multiple registries; \
                         supply an explicit handler_pin",
                        t.handler_key
                    ),
                ))
            }
        }
    }
    Ok(())
}

// ---------- repo rows / status ----------

async fn repo_row(st: &AppState, id: &str) -> Result<Option<Value>, ApiError> {
    Ok(fetch_one(
        &st.pool,
        "SELECT * FROM handler_repos WHERE id = ?",
        &[json!(id)],
    )
    .await?)
}

/// Repo visible to owner (own repos + system local registry).
async fn owned_repo(st: &AppState, owner_id: &str, id: &str) -> Result<Value, ApiError> {
    let row = repo_row(st, id)
        .await?
        .ok_or_else(|| not_found("handler repo"))?;
    if row["owner_id"].as_str() != Some(owner_id) && row["owner_id"].as_str() != Some(SYSTEM_OWNER)
    {
        return Err(not_found("handler repo"));
    }
    Ok(row)
}

fn clone_path_of(row: &Value) -> Option<PathBuf> {
    row["clone_path"].as_str().map(PathBuf::from)
}

fn is_local(row: &Value) -> bool {
    row["id"].as_str() == Some(LOCAL_REPO_ID)
}

/// Live git status fields: remote_url, ahead/behind vs
/// origin/<branch>, dirty working tree, merge conflict state,
/// remote_empty (origin configured, no remote refs after fetch),
/// unrelated (no merge base with origin/<branch>).
async fn git_status_fields(row: &Value) -> Value {
    let mut fields = json!({
        "remote_url": row["remote_url"],
        "ahead": Value::Null,
        "behind": Value::Null,
        "dirty": false,
        "conflict": false,
        "remote_empty": false,
        "unrelated": false,
    });
    let Some(dir) = clone_path_of(row) else {
        return fields;
    };
    if !dir.join(".git").exists() {
        return fields;
    }
    if let Ok(url) = git_ok(Some(&dir), &["remote", "get-url", "origin"]).await {
        if !url.is_empty() {
            fields["remote_url"] = json!(url);
        }
    }
    let has_origin = fields["remote_url"].as_str().is_some_and(|u| !u.is_empty());
    if let Ok(status) = git_ok(Some(&dir), &["status", "--porcelain"]).await {
        fields["dirty"] = json!(!status.trim().is_empty());
    }
    let unmerged = git_ok(Some(&dir), &["diff", "--name-only", "--diff-filter=U"])
        .await
        .unwrap_or_default();
    fields["conflict"] = json!(dir.join(".git/MERGE_HEAD").exists() || !unmerged.trim().is_empty());
    if has_origin {
        let remote_refs = git_ok(
            Some(&dir),
            &["for-each-ref", "--format=%(refname)", "refs/remotes/origin"],
        )
        .await
        .unwrap_or_default();
        fields["remote_empty"] = json!(remote_refs.trim().is_empty());
        let branch = row["branch"].as_str().unwrap_or("main");
        let remote_ref = format!("refs/remotes/origin/{branch}");
        let remote_head = git_ok(Some(&dir), &["rev-parse", "--verify", "-q", &remote_ref])
            .await
            .unwrap_or_default();
        let local_head = git_ok(Some(&dir), &["rev-parse", "--verify", "-q", "HEAD"])
            .await
            .unwrap_or_default();
        if !remote_head.is_empty() && !local_head.is_empty() {
            let counts = git_ok(
                Some(&dir),
                &[
                    "rev-list",
                    "--left-right",
                    "--count",
                    &format!("HEAD...{remote_ref}"),
                ],
            )
            .await
            .unwrap_or_default();
            let mut parts = counts.split_whitespace();
            if let (Some(ahead), Some(behind)) = (parts.next(), parts.next()) {
                fields["ahead"] = json!(ahead.parse::<i64>().unwrap_or(0));
                fields["behind"] = json!(behind.parse::<i64>().unwrap_or(0));
            }
            let base = git(
                Some(&dir),
                &["merge-base", "HEAD", &remote_ref],
                GIT_SHORT_TIMEOUT,
            )
            .await;
            fields["unrelated"] = json!(matches!(base, Ok(out) if !out.success));
        }
    }
    fields
}

async fn repo_view(st: &AppState, row: &Value) -> Value {
    let handler_count = if row["status"].as_str() == Some("archived") {
        0
    } else {
        fetch_one(
            &st.pool,
            "SELECT COUNT(*) AS n FROM handler_entries \
             WHERE repo_id = ? AND commit_sha = ?",
            &[row["id"].clone(), row["current_commit"].clone()],
        )
        .await
        .ok()
        .flatten()
        .and_then(|r| r["n"].as_i64())
        .unwrap_or(0)
    };
    let status = git_status_fields(row).await;
    json!({
        "id": row["id"],
        "name": row["name"],
        "source": row["source"],
        "branch": row["branch"],
        "status": row["status"],
        "current_commit": row["current_commit"],
        "pending_commit": row["pending_commit"],
        "pending_diff": row["pending_diff_json"],
        "last_sync_at": row["last_sync_at"],
        "last_error": row["last_error"],
        "created_at": row["created_at"],
        "updated_at": row["updated_at"],
        "handler_count": handler_count,
        "local": is_local(row),
        "local_path": row["clone_path"],
        "remote_url": status["remote_url"],
        "ahead": status["ahead"],
        "behind": status["behind"],
        "dirty": status["dirty"],
        "conflict": status["conflict"],
        "remote_empty": status["remote_empty"],
        "unrelated": status["unrelated"],
    })
}

async fn update_repo(st: &AppState, id: &str, sets: &[(&str, Value)]) -> anyhow::Result<()> {
    let mut sql = String::from("UPDATE handler_repos SET updated_at = ?");
    let mut binds = vec![json!(now_rfc3339())];
    for (col, value) in sets {
        sql.push_str(&format!(", {col} = ?"));
        binds.push(value.clone());
    }
    sql.push_str(" WHERE id = ?");
    binds.push(json!(id));
    crate::db::execute(&st.pool, &sql, &binds).await?;
    Ok(())
}

/// Snapshot discovered handlers as entries for `commit` (history
/// retained; re-confirming the same commit refreshes in place).
async fn store_entries(
    st: &AppState,
    repo: &Value,
    commit: &str,
    handlers: &[DiscoveredHandler],
) -> anyhow::Result<()> {
    for h in handlers {
        crate::db::execute(
            &st.pool,
            "INSERT INTO handler_entries (id, repo_id, owner_id, handler_key, \
             namespace, name, version, schema_version, language, path, commit_sha, \
             source_hash, spec_json, source_text, handler_toml, readme, effect_class, \
             mutating, permissions_json, description, tags_json, created_at) \
             VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) \
             ON CONFLICT(repo_id, handler_key, commit_sha) DO UPDATE SET \
             source_hash = excluded.source_hash, spec_json = excluded.spec_json, \
             source_text = excluded.source_text, handler_toml = excluded.handler_toml, \
             readme = excluded.readme, version = excluded.version, \
             schema_version = excluded.schema_version, language = excluded.language, \
             path = excluded.path, namespace = excluded.namespace, name = excluded.name, \
             effect_class = excluded.effect_class, mutating = excluded.mutating, \
             permissions_json = excluded.permissions_json, \
             description = excluded.description, tags_json = excluded.tags_json",
            &[
                json!(new_id()),
                repo["id"].clone(),
                repo["owner_id"].clone(),
                json!(h.spec.handler_key),
                json!(h.spec.namespace),
                json!(h.spec.name),
                json!(h.spec.version),
                json!(h.spec.schema_version),
                json!(h.spec.language.as_str()),
                json!(h.spec.path),
                json!(commit),
                json!(h.source_hash),
                json!(serde_json::to_string(&h.spec).unwrap_or_default()),
                json!(h.source_text),
                json!(h.handler_toml),
                h.readme.clone().map(|r| json!(r)).unwrap_or(Value::Null),
                json!(serde_json::to_value(h.spec.effect_class)
                    .unwrap_or(Value::Null)
                    .as_str()
                    .unwrap_or("pure")),
                json!(if h.spec.mutating { 1 } else { 0 }),
                json!(serde_json::to_string(&h.spec.permissions).unwrap_or_default()),
                json!(h.spec.description),
                json!(serde_json::to_string(&h.spec.tags).unwrap_or_default()),
                json!(now_rfc3339()),
            ],
        )
        .await?;
    }
    Ok(())
}

/// Diff candidate handlers against the repo's current entries.
async fn pending_diff(
    st: &AppState,
    repo: &Value,
    candidate_commit: &str,
    candidate: &[DiscoveredHandler],
) -> Value {
    let repo_id = repo["id"].as_str().unwrap_or("");
    let repo_name = repo["name"].as_str().unwrap_or("");
    let current = match repo["current_commit"].as_str() {
        Some(commit) => fetch_all(
            &st.pool,
            "SELECT * FROM handler_entries WHERE repo_id = ? AND commit_sha = ?",
            &[json!(repo_id), json!(commit)],
        )
        .await
        .unwrap_or_default(),
        None => Vec::new(),
    };
    let current_by_key: HashMap<String, &Value> = current
        .iter()
        .filter_map(|r| r["handler_key"].as_str().map(|k| (k.to_string(), r)))
        .collect();
    let candidate_keys: HashSet<&str> = candidate
        .iter()
        .map(|h| h.spec.handler_key.as_str())
        .collect();
    let mut added = Vec::new();
    let mut changed = Vec::new();
    let mut unchanged = 0usize;
    for h in candidate {
        match current_by_key.get(&h.spec.handler_key) {
            None => added.push(h.summary(repo_id, repo_name, candidate_commit)),
            Some(before) => {
                if before["source_hash"].as_str() == Some(h.source_hash.as_str())
                    && before["version"].as_str() == Some(h.spec.version.as_str())
                {
                    unchanged += 1;
                } else {
                    changed.push(json!({
                        "handler_key": h.spec.handler_key,
                        "before": entry_item_json(before, repo_name),
                        "after": h.summary(repo_id, repo_name, candidate_commit),
                    }));
                }
            }
        }
    }
    let removed: Vec<Value> = current
        .iter()
        .filter(|r| {
            r["handler_key"]
                .as_str()
                .is_some_and(|k| !candidate_keys.contains(k))
        })
        .map(|r| entry_item_json(r, repo_name))
        .collect();
    json!({
        "added": added,
        "changed": changed,
        "removed": removed,
        "unchanged_count": unchanged,
    })
}

/// Activate `commit` for a repo: discover, snapshot entries, move
/// current_commit, clear pending. Returns the diff vs the previous
/// current entries. Discovery errors leave activation untouched.
async fn activate_commit(st: &AppState, repo: &Value, commit: &str) -> Result<Value, Vec<String>> {
    let dir = clone_path_of(repo).ok_or_else(|| vec!["repo has no clone path".to_string()])?;
    let handlers = discover_handlers(&dir, commit).await?;
    let diff = pending_diff(st, repo, commit, &handlers).await;
    store_entries(st, repo, commit, &handlers)
        .await
        .map_err(|e| vec![e.to_string()])?;
    update_repo(
        st,
        repo["id"].as_str().unwrap_or(""),
        &[
            ("status", json!("active")),
            ("current_commit", json!(commit)),
            ("pending_commit", Value::Null),
            ("pending_diff_json", Value::Null),
            ("last_sync_at", json!(now_rfc3339())),
            ("last_error", Value::Null),
            ("archived_at", Value::Null),
        ],
    )
    .await
    .map_err(|e| vec![e.to_string()])?;
    Ok(diff)
}

// ---------- local registry (lake/handlers-repo) ----------

/// Seed files for a fresh local handler repo (also shipped as the
/// examples/handler-registry fixture). Written only on first init;
/// existing repos/user edits are never overwritten.
pub const SEED_FILES: &[(&str, &str)] = &[
    (
        "registry.toml",
        "# RAXOR handler registry. Handlers live under\n\
         # handlers/<namespace>/<name>/ with handler.toml + entry\n\
         # (main.py | main.ts | main.sh). See docs/HANDLER-REGISTRY.md.\n\
         name = \"local\"\ndescription = \"Local RAXOR handler registry\"\n",
    ),
    (
        "handlers/com.example/text/word-count/handler.toml",
        "version = \"1.0.0\"\nschema_version = 1\nlanguage = \"python\"\nentry = \"main.py\"\n\
         description = \"Count words in text\"\neffect_class = \"pure\"\nmutating = false\n\
         tags = [\"text\", \"count\", \"words\"]\nretryable_error_classes = []\n\
         input_schema = '''\n{\"type\":\"object\",\"required\":[\"text\"],\"properties\":{\"text\":{\"type\":\"string\"}}}\n'''\n\
         output_schema = '''\n{\"type\":\"object\",\"required\":[\"words\",\"chars\"],\"properties\":{\"words\":{\"type\":\"integer\",\"minimum\":0},\"chars\":{\"type\":\"integer\",\"minimum\":0}}}\n'''\n\n\
         [permissions]\nnetwork = false\nworkspace = \"none\"\nenv = []\n",
    ),
    (
        "handlers/com.example/text/word-count/main.py",
        "#!/usr/bin/env python3\n\"\"\"Count words in input text. Envelope on stdin, JSON on stdout.\"\"\"\nimport json\nimport sys\n\n\ndef main() -> None:\n    envelope = json.load(sys.stdin)\n    text = envelope.get(\"input\", {}).get(\"text\", \"\")\n    print(json.dumps({\"words\": len(text.split()), \"chars\": len(text)}))\n\n\nif __name__ == \"__main__\":\n    main()\n",
    ),
    (
        "handlers/com.example/text/word-count/README.md",
        "# word-count\n\nCounts words and characters in `input.text` (python example handler).\n",
    ),
    (
        "handlers/com.example/text/word-count/test_input.json",
        "{\"text\": \"hello brave new world\"}\n",
    ),
    (
        "handlers/com.example/text/word-count/test_output.json",
        "{\"words\": 4, \"chars\": 21}\n",
    ),
    (
        "handlers/com.example/text/slugify/handler.toml",
        "version = \"1.0.0\"\nschema_version = 1\nlanguage = \"typescript\"\nentry = \"main.ts\"\n\
         description = \"Slugify text into a URL slug\"\neffect_class = \"pure\"\nmutating = false\n\
         tags = [\"text\", \"slug\"]\nretryable_error_classes = []\n\
         input_schema = '''\n{\"type\":\"object\",\"required\":[\"text\"],\"properties\":{\"text\":{\"type\":\"string\"}}}\n'''\n\
         output_schema = '''\n{\"type\":\"object\",\"required\":[\"slug\"],\"properties\":{\"slug\":{\"type\":\"string\"}}}\n'''\n\n\
         [permissions]\nnetwork = false\nworkspace = \"none\"\nenv = []\n",
    ),
    (
        "handlers/com.example/text/slugify/main.ts",
        "// Slugify input text. Envelope on stdin, JSON on stdout.\n// Erasable TypeScript only (Node native type stripping).\nimport { readFileSync } from \"node:fs\";\n\ninterface Envelope {\n  input: { text?: string };\n}\n\nconst envelope = JSON.parse(readFileSync(0, \"utf8\")) as Envelope;\nconst text: string = envelope.input?.text ?? \"\";\nconst slug: string = text\n  .toLowerCase()\n  .replace(/[^a-z0-9]+/g, \"-\")\n  .replace(/^-+|-+$/g, \"\");\nconsole.log(JSON.stringify({ slug }));\n",
    ),
    (
        "handlers/com.example/text/slugify/README.md",
        "# slugify\n\nTurns `input.text` into a URL slug (TypeScript example handler).\n",
    ),
    (
        "handlers/com.example/text/slugify/test_input.json",
        "{\"text\": \"Hello, Brave New World!\"}\n",
    ),
    (
        "handlers/com.example/text/slugify/test_output.json",
        "{\"slug\": \"hello-brave-new-world\"}\n",
    ),
    (
        "handlers/com.example/text/line-count/handler.toml",
        "version = \"1.0.0\"\nschema_version = 1\nlanguage = \"bash\"\nentry = \"main.sh\"\n\
         description = \"Count lines in text\"\neffect_class = \"pure\"\nmutating = false\n\
         tags = [\"text\", \"count\", \"lines\"]\nretryable_error_classes = []\n\
         input_schema = '''\n{\"type\":\"object\",\"required\":[\"text\"],\"properties\":{\"text\":{\"type\":\"string\"}}}\n'''\n\
         output_schema = '''\n{\"type\":\"object\",\"required\":[\"lines\"],\"properties\":{\"lines\":{\"type\":\"integer\",\"minimum\":0}}}\n'''\n\n\
         [permissions]\nnetwork = false\nworkspace = \"none\"\nenv = []\n",
    ),
    (
        "handlers/com.example/text/line-count/main.sh",
        "#!/usr/bin/env bash\n# Count lines in input text. Envelope JSON on stdin; the text is\n# extracted with python3 when available, else lines of stdin.\nset -euo pipefail\ninput=\"$(cat)\"\nif command -v python3 >/dev/null 2>&1; then\n  printf '%s' \"$input\" | python3 -c '\nimport json, sys\nenvelope = json.load(sys.stdin)\ntext = envelope.get(\"input\", {}).get(\"text\", \"\")\nlines = 0 if text == \"\" else text.count(chr(10)) + (0 if text.endswith(chr(10)) else 1)\nprint(json.dumps({\"lines\": lines}))\n'\nelse\n  printf '{\"lines\": 0}\\n'\nfi\n",
    ),
    (
        "handlers/com.example/text/line-count/README.md",
        "# line-count\n\nCounts lines in `input.text` (bash example handler).\n",
    ),
    (
        "handlers/com.example/text/line-count/test_input.json",
        "{\"text\": \"one\\ntwo\\nthree\"}\n",
    ),
    (
        "handlers/com.example/text/line-count/test_output.json",
        "{\"lines\": 3}\n",
    ),
];

async fn ensure_git_identity(dir: &FsPath) {
    for (key, value) in [("user.name", "raxor"), ("user.email", "raxor@localhost")] {
        let current = git_ok(Some(dir), &["config", "--local", "--get", key])
            .await
            .unwrap_or_default();
        if current.is_empty() {
            let _ = git_ok(Some(dir), &["config", "--local", key, value]).await;
        }
    }
}

/// Init/register the local handler repo. Idempotent:
/// - absent/empty dir: init, seed examples, initial commit,
///   register active (auto-confirmed, it is ours);
/// - existing git repo with HEAD: register/activate from HEAD
///   (fresh DB recovers from the repo; user commits activate on
///   restart; a pending remote candidate is preserved);
/// - existing non-git non-empty dir: never clobbered — the repo
///   row carries status=error with the reason;
/// - invalid handlers at HEAD: status=error, previous current
///   entries (if any) stay active.
pub async fn ensure_local_registry(st: &AppState) -> anyhow::Result<()> {
    if !st.cfg.workflows_enabled {
        return Ok(());
    }
    let dir = st.cfg.lake_dir.join("handlers-repo");
    let now = now_rfc3339();
    // Ensure the row exists first so error states are visible.
    crate::db::execute(
        &st.pool,
        "INSERT INTO handler_repos (id, owner_id, name, source, branch, status, \
         clone_path, created_at, updated_at) VALUES (?, 'system', 'Local handlers', ?, \
         'main', 'pending_review', ?, ?, ?) ON CONFLICT(id) DO NOTHING",
        &[
            json!(LOCAL_REPO_ID),
            json!(dir.to_string_lossy()),
            json!(dir.to_string_lossy()),
            json!(now.clone()),
            json!(now),
        ],
    )
    .await?;
    let repo = repo_row(st, LOCAL_REPO_ID)
        .await
        .map_err(|e| anyhow::anyhow!(e.1))?
        .ok_or_else(|| anyhow::anyhow!("local handler repo row vanished"))?;
    // Keep clone_path/source path current if the lake moved.
    if repo["clone_path"].as_str() != Some(dir.to_string_lossy().as_ref()) {
        update_repo(
            st,
            LOCAL_REPO_ID,
            &[("clone_path", json!(dir.to_string_lossy()))],
        )
        .await?;
    }

    let fail = |st: AppState, message: String| async move {
        let _ = update_repo(
            &st,
            LOCAL_REPO_ID,
            &[("status", json!("error")), ("last_error", json!(message))],
        )
        .await;
    };

    let exists = dir.exists();
    let is_git = dir.join(".git").exists();
    let dir_empty = exists
        && std::fs::read_dir(&dir)
            .map(|mut d| d.next().is_none())
            .unwrap_or(false);
    if exists && !is_git && !dir_empty {
        fail(
            st.clone(),
            format!(
                "{} exists but is not a git repository; refusing to clobber it — \
                 move it aside or git init it yourself, then restart",
                dir.display()
            ),
        )
        .await;
        return Ok(());
    }
    if !is_git {
        std::fs::create_dir_all(&dir)?;
        if let Err(e) = git_ok(Some(&dir), &["init", "-b", "main"]).await {
            // Older git without -b.
            let _ = git_ok(Some(&dir), &["init"]).await;
            let _ = git_ok(Some(&dir), &["symbolic-ref", "HEAD", "refs/heads/main"]).await;
            if !dir.join(".git").exists() {
                fail(st.clone(), format!("git init failed: {e}")).await;
                return Ok(());
            }
        }
        ensure_git_identity(&dir).await;
        for (rel, content) in SEED_FILES {
            let path = dir.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            if !path.exists() {
                std::fs::write(&path, content)?;
            }
        }
        let _ = git_ok(Some(&dir), &["add", "-A"]).await;
        if let Err(e) = git_ok(
            Some(&dir),
            &["commit", "-m", "Seed local handler registry examples"],
        )
        .await
        {
            fail(st.clone(), format!("initial commit failed: {e}")).await;
            return Ok(());
        }
    }
    ensure_git_identity(&dir).await;
    let head = git_ok(Some(&dir), &["rev-parse", "--verify", "-q", "HEAD"])
        .await
        .unwrap_or_default();
    if head.is_empty() {
        fail(
            st.clone(),
            "local handler repo has no commits; commit your handlers (or remove \
             the directory to reseed) and restart"
                .into(),
        )
        .await;
        return Ok(());
    }
    let branch = git_ok(Some(&dir), &["symbolic-ref", "--short", "-q", "HEAD"])
        .await
        .unwrap_or_default();
    if !branch.is_empty() && repo["branch"].as_str() != Some(branch.as_str()) {
        let _ = update_repo(st, LOCAL_REPO_ID, &[("branch", json!(branch))]).await;
    }
    // A merge in progress must be resolved/aborted by the user;
    // do not activate a conflicted tree.
    if dir.join(".git/MERGE_HEAD").exists() {
        fail(
            st.clone(),
            "local handler repo has a merge in progress; resolve or abort it \
             (POST /handler-repos/local/merge/resolve|abort)"
                .into(),
        )
        .await;
        return Ok(());
    }
    if repo["current_commit"].as_str() == Some(head.as_str())
        && repo["status"].as_str() == Some("active")
    {
        return Ok(()); // idempotent restart
    }
    let repo = repo_row(st, LOCAL_REPO_ID)
        .await
        .map_err(|e| anyhow::anyhow!(e.1))?
        .unwrap_or(repo);
    match activate_commit(st, &repo, &head).await {
        Ok(_) => {
            // activate_commit cleared pending; restore a pending
            // remote candidate if one was under review.
            if let (Some(pending), Some(diff)) = (
                repo["pending_commit"].as_str(),
                Some(repo["pending_diff_json"].clone()),
            ) {
                if !diff.is_null() {
                    let _ = update_repo(
                        st,
                        LOCAL_REPO_ID,
                        &[
                            ("status", json!("pending_review")),
                            ("pending_commit", json!(pending)),
                            ("pending_diff_json", diff.to_string().into()),
                        ],
                    )
                    .await;
                }
            }
        }
        Err(errors) => {
            let message = format!(
                "local handler repo at {head} failed validation: {}",
                errors.join("; ")
            );
            // Keep previous current entries active when we have any.
            let status = "error";
            let _ = update_repo(
                st,
                LOCAL_REPO_ID,
                &[("status", json!(status)), ("last_error", json!(message))],
            )
            .await;
        }
    }
    Ok(())
}

/// Parse `RAXOR_HANDLER_REPOS`: comma/newline/semicolon separated
/// local paths, `file://` URLs, or remote git URLs.
pub fn parse_handler_repos_env(raw: &str) -> Vec<String> {
    raw.split([',', '\n', ';'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_git_source)
        .collect()
}

pub fn auto_confirm_handlers_env(raw: Option<&str>) -> bool {
    matches!(
        raw.map(str::trim),
        Some("1") | Some("true") | Some("TRUE") | Some("yes")
    )
}

/// Fresh-lake sole execution: register handler repos named by
/// `RAXOR_HANDLER_REPOS` (local path / `file://` / URL) as
/// system-owned repos at startup, syncing local changes on each
/// restart. Discovery parks `pending_review`; activation
/// (confirm, pinning commit + per-handler source hash) happens
/// only with the explicit `RAXOR_AUTO_CONFIRM_HANDLERS=1`.
/// Failures are recorded on the repo row / logged, never fatal.
pub async fn ensure_configured_handler_repos(st: &AppState) -> anyhow::Result<()> {
    let raw = std::env::var("RAXOR_HANDLER_REPOS").unwrap_or_default();
    let sources = parse_handler_repos_env(&raw);
    if sources.is_empty() {
        return Ok(());
    }
    let auto =
        auto_confirm_handlers_env(std::env::var("RAXOR_AUTO_CONFIRM_HANDLERS").ok().as_deref());
    ensure_handler_repos(st, &sources, auto).await
}

/// Testable core of [`ensure_configured_handler_repos`].
pub async fn ensure_handler_repos(
    st: &AppState,
    sources: &[String],
    auto_confirm: bool,
) -> anyhow::Result<()> {
    if !st.cfg.workflows_enabled {
        return Ok(());
    }
    for source in sources {
        let source = normalize_git_source(source);
        if let Err(e) = register_configured_repo(st, &source, auto_confirm).await {
            tracing::warn!("configured handler repo {source}: {e}");
        }
    }
    Ok(())
}

async fn register_configured_repo(
    st: &AppState,
    source: &str,
    auto_confirm: bool,
) -> Result<(), String> {
    validate_git_source(source)?;
    let identity = || {
        Some(Extension(AuthIdentity {
            key_id: SYSTEM_OWNER.to_string(),
            scopes: vec![
                "read".into(),
                "run".into(),
                "approve".into(),
                "admin".into(),
            ],
        }))
    };
    let existing = fetch_one(
        &st.pool,
        "SELECT * FROM handler_repos WHERE owner_id = 'system' AND source = ? \
         AND status != 'archived' ORDER BY created_at DESC LIMIT 1",
        &[json!(source)],
    )
    .await
    .map_err(|e| e.to_string())?;
    let repo_id = match existing {
        Some(row) => {
            let id = row["id"].as_str().unwrap_or_default().to_string();
            // Sync local changes (fetch from the local path /
            // file:// origin — no network for local repos).
            let _ = sync_repo(
                State(st.clone()),
                identity(),
                axum::extract::Path(id.clone()),
            )
            .await;
            id
        }
        None => {
            let resp = create_repo(
                State(st.clone()),
                identity(),
                Json(json!({"source": source})),
            )
            .await
            .map_err(|e| e.1)?;
            let bytes = axum::body::to_bytes(resp.into_body(), 8 << 20)
                .await
                .map_err(|e| e.to_string())?;
            let view: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            if view["status"].as_str() == Some("error") {
                return Err(view["last_error"]
                    .as_str()
                    .unwrap_or("handler repo registration failed")
                    .to_string());
            }
            view["id"].as_str().unwrap_or_default().to_string()
        }
    };
    if auto_confirm {
        let row = repo_row(st, &repo_id)
            .await
            .map_err(|e| e.1)?
            .ok_or("configured handler repo vanished")?;
        if let Some(pending) = row["pending_commit"].as_str() {
            let pending = pending.to_string();
            confirm_repo(
                State(st.clone()),
                identity(),
                axum::extract::Path(repo_id),
                Some(Json(json!({"commit_sha": pending}))),
            )
            .await
            .map_err(|e| e.1)?;
        }
    }
    Ok(())
}

// ---------- API: handlers + repos ----------

/// GET /api/v1/workflow-handlers — builtin specs + the owner's
/// current script handlers.
pub async fn list_workflow_handlers(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let mut items: Vec<Value> = handler_registry()
        .iter()
        .map(|h| serde_json::to_value(h).unwrap_or(Value::Null))
        .collect();
    for row in current_entries(&st, &owner_id).await? {
        items.push(entry_item_json(
            &row,
            row["repo_name"].as_str().unwrap_or(""),
        ));
    }
    Ok(Json(json!({ "items": items })).into_response())
}

pub async fn list_repos(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let rows = fetch_all(
        &st.pool,
        "SELECT * FROM handler_repos WHERE owner_id = ? OR owner_id = 'system' \
         ORDER BY created_at",
        &[json!(owner_id)],
    )
    .await?;
    let mut items = Vec::new();
    for row in &rows {
        items.push(repo_view(&st, row).await);
    }
    Ok(Json(json!({ "items": items })).into_response())
}

pub async fn get_repo(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let repo = owned_repo(&st, &owner_id, &id).await?;
    Ok(Json(repo_view(&st, &repo).await).into_response())
}

/// POST /api/v1/handler-repos {name?, source, branch?} — clone to
/// the lake cache, discover+validate at the candidate commit, and
/// park it as pending_review. Nothing activates until confirm.
pub async fn create_repo(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let source = normalize_git_source(body["source"].as_str().unwrap_or(""));
    validate_git_source(&source).map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    let branch = body["branch"]
        .as_str()
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .map(str::to_string);
    if let Some(b) = &branch {
        validate_branch(b).map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    }
    let name = body["name"]
        .as_str()
        .map(str::trim)
        .filter(|n| !n.is_empty() && n.chars().count() <= 200)
        .map(str::to_string)
        .unwrap_or_else(|| {
            source
                .trim_end_matches('/')
                .rsplit(['/', ':'])
                .next()
                .unwrap_or("handlers")
                .trim_end_matches(".git")
                .to_string()
        });
    let duplicate = fetch_one(
        &st.pool,
        "SELECT id FROM handler_repos WHERE owner_id = ? AND source = ? \
         AND COALESCE(branch, '') = COALESCE(?, '') AND status != 'archived'",
        &[
            json!(owner_id),
            json!(source),
            branch.clone().map(|b| json!(b)).unwrap_or(Value::Null),
        ],
    )
    .await?;
    if duplicate.is_some() {
        return Err(err(
            StatusCode::CONFLICT,
            "a handler repo with this source and branch already exists",
        ));
    }
    let id = new_id();
    let clone_dir = st.cfg.lake_dir.join("handler-repos").join(&id).join("repo");
    let now = now_rfc3339();
    crate::db::execute(
        &st.pool,
        "INSERT INTO handler_repos (id, owner_id, name, source, branch, status, \
         clone_path, created_at, updated_at) VALUES (?,?,?,?,?,'pending_review',?,?,?)",
        &[
            json!(id),
            json!(owner_id),
            json!(name),
            json!(source),
            branch.clone().map(|b| json!(b)).unwrap_or(Value::Null),
            json!(clone_dir.to_string_lossy()),
            json!(now.clone()),
            json!(now),
        ],
    )
    .await?;
    if let Some(parent) = clone_dir.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut clone_args: Vec<String> = vec![
        "clone".into(),
        "--single-branch".into(),
        "--no-checkout".into(),
    ];
    if let Some(b) = &branch {
        clone_args.push("--branch".into());
        clone_args.push(b.clone());
    }
    clone_args.push("--".into());
    clone_args.push(source.clone());
    clone_args.push(clone_dir.to_string_lossy().to_string());
    let clone_refs: Vec<&str> = clone_args.iter().map(|s| s.as_str()).collect();
    let clone_result = git(None, &clone_refs, GIT_TIMEOUT).await;
    let repo = repo_row(&st, &id).await?.unwrap_or(Value::Null);
    match clone_result {
        Ok(out) if out.success => {}
        Ok(out) => {
            let message = format!("clone failed: {}", truncate(&out.stderr, 1000));
            let _ = update_repo(
                &st,
                &id,
                &[("status", json!("error")), ("last_error", json!(message))],
            )
            .await;
            let repo = repo_row(&st, &id).await?.unwrap_or(repo);
            return Ok((StatusCode::CREATED, Json(repo_view(&st, &repo).await)).into_response());
        }
        Err(e) => {
            let _ = update_repo(
                &st,
                &id,
                &[("status", json!("error")), ("last_error", json!(e))],
            )
            .await;
            let repo = repo_row(&st, &id).await?.unwrap_or(repo);
            return Ok((StatusCode::CREATED, Json(repo_view(&st, &repo).await)).into_response());
        }
    }
    // Resolve branch + candidate commit from the clone HEAD.
    let detected_branch = git_ok(Some(&clone_dir), &["symbolic-ref", "--short", "-q", "HEAD"])
        .await
        .unwrap_or_default();
    let branch = branch.or(if detected_branch.is_empty() {
        None
    } else {
        Some(detected_branch)
    });
    if let Some(b) = &branch {
        let _ = update_repo(&st, &id, &[("branch", json!(b))]).await;
    }
    let candidate = git_ok(Some(&clone_dir), &["rev-parse", "--verify", "-q", "HEAD"])
        .await
        .unwrap_or_default();
    let repo = repo_row(&st, &id).await?.unwrap_or(repo);
    if candidate.is_empty() {
        let _ = update_repo(
            &st,
            &id,
            &[
                ("status", json!("error")),
                (
                    "last_error",
                    json!("source repo has no commits on the selected branch"),
                ),
            ],
        )
        .await;
    } else {
        match discover_handlers(&clone_dir, &candidate).await {
            Ok(handlers) => {
                let diff = pending_diff(&st, &repo, &candidate, &handlers).await;
                let _ = update_repo(
                    &st,
                    &id,
                    &[
                        ("status", json!("pending_review")),
                        ("pending_commit", json!(candidate)),
                        ("pending_diff_json", json!(diff.to_string())),
                        ("last_sync_at", json!(now_rfc3339())),
                        ("last_error", Value::Null),
                    ],
                )
                .await;
            }
            Err(errors) => {
                let _ = update_repo(
                    &st,
                    &id,
                    &[
                        ("status", json!("error")),
                        ("pending_commit", json!(candidate)),
                        (
                            "last_error",
                            json!(format!("handler discovery failed: {}", errors.join("; "))),
                        ),
                    ],
                )
                .await;
            }
        }
    }
    let repo = repo_row(&st, &id).await?.unwrap_or(repo);
    Ok((StatusCode::CREATED, Json(repo_view(&st, &repo).await)).into_response())
}

async fn fetch_candidate(st: &AppState, repo: &Value) -> Result<String, ApiError> {
    let dir = clone_path_of(repo)
        .ok_or_else(|| err(StatusCode::CONFLICT, "repo has no clone; re-add it"))?;
    if !dir.join(".git").exists() {
        return Err(err(
            StatusCode::CONFLICT,
            "repo clone is missing from the lake cache; re-add the repo",
        ));
    }
    let branch = repo["branch"].as_str().unwrap_or("main").to_string();
    let refspec = format!("+refs/heads/{branch}:refs/remotes/origin/{branch}");
    let out = git(Some(&dir), &["fetch", "origin", &refspec], GIT_TIMEOUT)
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, e))?;
    if !out.success {
        return Err(err(
            StatusCode::BAD_GATEWAY,
            format!("git fetch failed: {}", truncate(&out.stderr, 1000)),
        ));
    }
    let _ = st;
    let candidate = git_ok(
        Some(&dir),
        &[
            "rev-parse",
            "--verify",
            "-q",
            &format!("refs/remotes/origin/{branch}"),
        ],
    )
    .await
    .unwrap_or_default();
    if candidate.is_empty() {
        return Err(err(
            StatusCode::BAD_GATEWAY,
            format!("branch {branch} not found on origin"),
        ));
    }
    Ok(candidate)
}

/// POST /api/v1/handler-repos/{id}/sync — fetch and compute the
/// candidate diff. Never changes current handlers until confirm
/// (or, for the local repo, an explicit merge).
pub async fn sync_repo(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let repo = owned_repo(&st, &owner_id, &id).await?;
    if repo["status"].as_str() == Some("archived") {
        return Err(err(StatusCode::CONFLICT, "repo is archived"));
    }
    if is_local(&repo) {
        // Local sync = fetch origin (if configured) + report the
        // candidate diff; activation is via merge, never checkout.
        let dir = clone_path_of(&repo).unwrap_or_default();
        let has_origin = git_ok(Some(&dir), &["remote", "get-url", "origin"])
            .await
            .is_ok_and(|u| !u.is_empty());
        if !has_origin {
            return Ok(Json(repo_view(&st, &repo).await).into_response());
        }
    }
    let candidate = match fetch_candidate(&st, &repo).await {
        Ok(c) => c,
        Err(e) => {
            let _ = update_repo(&st, &id, &[("last_error", json!(e.1.clone()))]).await;
            return Err(e);
        }
    };
    if repo["current_commit"].as_str() == Some(candidate.as_str()) {
        let _ = update_repo(
            &st,
            &id,
            &[
                ("status", json!("active")),
                ("pending_commit", Value::Null),
                ("pending_diff_json", Value::Null),
                ("last_sync_at", json!(now_rfc3339())),
                ("last_error", Value::Null),
            ],
        )
        .await;
        let repo = repo_row(&st, &id).await?.unwrap_or(repo);
        return Ok(Json(repo_view(&st, &repo).await).into_response());
    }
    let dir = clone_path_of(&repo).unwrap_or_default();
    match discover_handlers(&dir, &candidate).await {
        Ok(handlers) => {
            let diff = pending_diff(&st, &repo, &candidate, &handlers).await;
            let _ = update_repo(
                &st,
                &id,
                &[
                    ("status", json!("pending_review")),
                    ("pending_commit", json!(candidate)),
                    ("pending_diff_json", json!(diff.to_string())),
                    ("last_sync_at", json!(now_rfc3339())),
                    ("last_error", Value::Null),
                ],
            )
            .await;
        }
        Err(errors) => {
            // Visible failure; current handlers untouched.
            let _ = update_repo(
                &st,
                &id,
                &[
                    ("status", json!("error")),
                    ("pending_commit", json!(candidate)),
                    ("pending_diff_json", Value::Null),
                    (
                        "last_error",
                        json!(format!("handler discovery failed: {}", errors.join("; "))),
                    ),
                    ("last_sync_at", json!(now_rfc3339())),
                ],
            )
            .await;
        }
    }
    let repo = repo_row(&st, &id).await?.unwrap_or(repo);
    Ok(Json(repo_view(&st, &repo).await).into_response())
}

/// POST /api/v1/handler-repos/{id}/confirm {commit_sha?}
pub async fn confirm_repo(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
    body: Option<Json<Value>>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let repo = owned_repo(&st, &owner_id, &id).await?;
    if is_local(&repo) {
        return Err(err(
            StatusCode::CONFLICT,
            "the local registry activates via explicit merge/commit, not confirm \
             (confirm would detach the working copy)",
        ));
    }
    if repo["status"].as_str() == Some("archived") {
        return Err(err(StatusCode::CONFLICT, "repo is archived"));
    }
    let pending = repo["pending_commit"]
        .as_str()
        .ok_or_else(|| err(StatusCode::CONFLICT, "no pending candidate to confirm"))?
        .to_string();
    if let Some(want) = body
        .as_ref()
        .and_then(|Json(b)| b["commit_sha"].as_str())
        .filter(|s| !s.is_empty())
    {
        if want != pending {
            return Err(err(
                StatusCode::CONFLICT,
                format!("commit_sha {want} does not match pending candidate {pending}"),
            ));
        }
    }
    let dir = clone_path_of(&repo).unwrap_or_default();
    // Checkout the clone to the confirmed commit (detached); draft
    // worktrees branch from current_commit explicitly.
    if let Err(e) = git_ok(Some(&dir), &["checkout", "-f", &pending]).await {
        return Err(err(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("checkout of confirmed commit failed: {e}"),
        ));
    }
    match activate_commit(&st, &repo, &pending).await {
        Ok(_diff) => {
            let repo = repo_row(&st, &id).await?.unwrap_or(repo);
            Ok(Json(repo_view(&st, &repo).await).into_response())
        }
        Err(errors) => Err(err(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("handler discovery failed: {}", errors.join("; ")),
        )),
    }
}

/// POST /api/v1/handler-repos/{id}/discard-pending — back to active
/// when a current commit exists; a never-confirmed repo is archived
/// (its clone stays in the lake for inspection; re-add to retry).
pub async fn discard_pending(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let repo = owned_repo(&st, &owner_id, &id).await?;
    let has_current = repo["current_commit"].as_str().is_some();
    let status = if has_current || is_local(&repo) {
        "active"
    } else {
        "archived"
    };
    update_repo(
        &st,
        &id,
        &[
            ("status", json!(status)),
            ("pending_commit", Value::Null),
            ("pending_diff_json", Value::Null),
            (
                "archived_at",
                if status == "archived" {
                    json!(now_rfc3339())
                } else {
                    Value::Null
                },
            ),
        ],
    )
    .await?;
    let repo = repo_row(&st, &id).await?.unwrap_or(repo);
    Ok(Json(repo_view(&st, &repo).await).into_response())
}

/// DELETE /api/v1/handler-repos/{id} — archive. Handlers leave the
/// current registry; pinned entries are retained and pinned
/// execution still runs from the stored snapshot.
pub async fn delete_repo(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let repo = owned_repo(&st, &owner_id, &id).await?;
    if is_local(&repo) {
        return Err(err(
            StatusCode::CONFLICT,
            "the local registry cannot be archived",
        ));
    }
    update_repo(
        &st,
        &id,
        &[
            ("status", json!("archived")),
            ("pending_commit", Value::Null),
            ("pending_diff_json", Value::Null),
            ("archived_at", json!(now_rfc3339())),
        ],
    )
    .await?;
    let repo = repo_row(&st, &id).await?.unwrap_or(repo);
    Ok(Json(repo_view(&st, &repo).await).into_response())
}

/// GET /api/v1/handler-repos/{id}/handlers?search=&namespace=
pub async fn list_repo_handlers(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let repo = owned_repo(&st, &owner_id, &id).await?;
    let mut items = Vec::new();
    if repo["status"].as_str() != Some("archived") {
        if let Some(commit) = repo["current_commit"].as_str() {
            let rows = fetch_all(
                &st.pool,
                "SELECT * FROM handler_entries WHERE repo_id = ? AND commit_sha = ? \
                 ORDER BY handler_key",
                &[json!(id), json!(commit)],
            )
            .await?;
            let search = q.get("search").map(|s| s.to_lowercase());
            let namespace = q.get("namespace").cloned();
            for row in &rows {
                if let Some(ns) = &namespace {
                    if row["namespace"].as_str() != Some(ns.as_str()) {
                        continue;
                    }
                }
                if let Some(search) = &search {
                    let haystack = format!(
                        "{} {} {} {}",
                        row["handler_key"].as_str().unwrap_or(""),
                        row["name"].as_str().unwrap_or(""),
                        row["description"].as_str().unwrap_or(""),
                        row["tags_json"]
                    )
                    .to_lowercase();
                    if !haystack.contains(search) {
                        continue;
                    }
                }
                items.push(entry_item_json(row, repo["name"].as_str().unwrap_or("")));
            }
        }
    }
    Ok(Json(json!({ "items": items })).into_response())
}

/// GET /api/v1/handler-repos/{id}/handlers/{key} — detail incl.
/// spec, readme, and source (capped) for review.
pub async fn get_repo_handler(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path((id, key)): Path<(String, String)>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let repo = owned_repo(&st, &owner_id, &id).await?;
    let commit = repo["current_commit"]
        .as_str()
        .ok_or_else(|| not_found("handler"))?;
    let row = fetch_one(
        &st.pool,
        "SELECT * FROM handler_entries WHERE repo_id = ? AND commit_sha = ? \
         AND handler_key = ?",
        &[json!(id), json!(commit), json!(key)],
    )
    .await?
    .ok_or_else(|| not_found("handler"))?;
    let mut item = entry_item_json(&row, repo["name"].as_str().unwrap_or(""));
    if let Some(obj) = item.as_object_mut() {
        obj.insert("spec".into(), row["spec_json"].clone());
        obj.insert("readme".into(), row["readme"].clone());
        obj.insert(
            "source".into(),
            json!(truncate(
                row["source_text"].as_str().unwrap_or(""),
                64 * 1024
            )),
        );
        obj.insert(
            "handler_toml".into(),
            json!(truncate(
                row["handler_toml"].as_str().unwrap_or(""),
                64 * 1024
            )),
        );
    }
    Ok(Json(item).into_response())
}

// ---------- drafts ----------

/// POST /api/v1/handler-repos/{id}/drafts — write a new handler
/// into a draft git worktree/branch in the lake clone. No commit,
/// no push: the user reviews, commits, and pushes themselves.
/// `id` may be "local" (the default registry).
pub async fn create_draft(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    create_draft_inner(&st, &owner_id, &id, &body).await
}

/// POST /api/v1/handler-repos/drafts — draft into the local
/// registry by default (body.repo_id overrides).
pub async fn create_draft_default(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let id = body["repo_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(LOCAL_REPO_ID)
        .to_string();
    create_draft_inner(&st, &owner_id, &id, &body).await
}

async fn create_draft_inner(st: &AppState, owner_id: &str, id: &str, body: &Value) -> ApiResult {
    let (status, view) = create_draft_value(st, owner_id, id, body).await?;
    Ok((status, Json(view)).into_response())
}

/// Draft creation core shared with Wave C autonomous repair: a
/// draft is files on a draft branch only — no commit, no pin, no
/// push — so a template revision may not reference it until the
/// user reviews/commits it and the registry confirms the pin.
pub(crate) async fn create_draft_value(
    st: &AppState,
    owner_id: &str,
    id: &str,
    body: &Value,
) -> Result<(StatusCode, Value), ApiError> {
    let repo = owned_repo(st, owner_id, id).await?;
    if repo["status"].as_str() == Some("archived") {
        return Err(err(StatusCode::CONFLICT, "repo is archived"));
    }
    let current_commit = repo["current_commit"]
        .as_str()
        .ok_or_else(|| {
            err(
                StatusCode::CONFLICT,
                "repo has no confirmed commit to branch a draft from",
            )
        })?
        .to_string();
    let namespace = body["namespace"].as_str().unwrap_or("");
    let name = body["name"].as_str().unwrap_or("");
    let dir_rel =
        draft_handler_dir(namespace, name).map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    let (handler_key, _, _) =
        handler_key_for_path(&dir_rel).map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    let language_raw = body["language"].as_str().unwrap_or("");
    let language = ScriptLanguage::parse(language_raw).ok_or_else(|| {
        err(
            StatusCode::BAD_REQUEST,
            "language must be python|typescript|bash",
        )
    })?;
    let source = body["source"].as_str().unwrap_or("");
    if source.is_empty() || source.len() > MAX_SOURCE_BYTES {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!("source is required (max {MAX_SOURCE_BYTES} bytes)"),
        ));
    }
    let version = body["version"]
        .as_str()
        .filter(|v| !v.is_empty() && v.len() <= 64)
        .unwrap_or("0.1.0")
        .to_string();
    let description = body["description"].as_str().unwrap_or("").to_string();
    if description.len() > 2000 {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "description exceeds 2000 chars",
        ));
    }
    let effect_raw = body["effect_class"].as_str().unwrap_or("pure");
    let effect_class = match effect_raw {
        "pure" => EffectClass::Pure,
        "local_idempotent" => EffectClass::LocalIdempotent,
        "external_non_idempotent" => EffectClass::ExternalNonIdempotent,
        _ => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "effect_class must be pure|local_idempotent|external_non_idempotent",
            ))
        }
    };
    let mutating = body["mutating"].as_bool().unwrap_or(false);
    let permissions: HandlerPermissions =
        serde_json::from_value(body["permissions"].clone()).unwrap_or_default();
    let input_schema = if body["input_schema"].is_object() {
        body["input_schema"].clone()
    } else {
        json!({"type": "object"})
    };
    let output_schema = if body["output_schema"].is_object() {
        body["output_schema"].clone()
    } else {
        json!({"type": "object"})
    };
    let tags: Vec<String> = body["tags"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|t| t.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let handler_toml = render_handler_toml(
        &version,
        language,
        &description,
        effect_class,
        mutating,
        &input_schema,
        &output_schema,
        &tags,
        &permissions,
    );
    // Validate the rendered spec before touching git.
    parse_handler_toml(&handler_toml, &dir_rel).map_err(|errs| {
        err(
            StatusCode::BAD_REQUEST,
            format!("invalid handler spec: {}", errs.join("; ")),
        )
    })?;
    // Duplicate: already a current handler in this repo.
    let existing = fetch_one(
        &st.pool,
        "SELECT id FROM handler_entries WHERE repo_id = ? AND commit_sha = ? \
         AND handler_key = ?",
        &[json!(id), json!(current_commit), json!(handler_key)],
    )
    .await?;
    if existing.is_some() {
        return Err(err(
            StatusCode::CONFLICT,
            format!("handler {handler_key} already exists in this repo"),
        ));
    }
    let clone_dir = clone_path_of(&repo).unwrap_or_default();
    let short = &new_id().replace('-', "")[..8];
    let branch = format!(
        "raxor/draft-{}-{}-{short}",
        namespace.replace(['.', '/'], "-"),
        name
    );
    validate_branch(&branch).map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    let worktree = if is_local(&repo) {
        st.cfg
            .lake_dir
            .join("handlers-repo-worktrees")
            .join(branch.replace('/', "-"))
    } else {
        st.cfg
            .lake_dir
            .join("handler-repos")
            .join(id)
            .join("drafts")
            .join(branch.replace('/', "-"))
    };
    if let Some(parent) = worktree.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    git_ok(
        Some(&clone_dir),
        &[
            "worktree",
            "add",
            "-b",
            &branch,
            &worktree.to_string_lossy(),
            &current_commit,
        ],
    )
    .await
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let handler_dir = worktree.join(&dir_rel);
    if handler_dir.exists() {
        let _ = git_ok(
            Some(&clone_dir),
            &["worktree", "remove", "--force", &worktree.to_string_lossy()],
        )
        .await;
        let _ = git_ok(Some(&clone_dir), &["branch", "-D", &branch]).await;
        return Err(err(
            StatusCode::CONFLICT,
            format!("handler path {dir_rel} already exists in the repo"),
        ));
    }
    std::fs::create_dir_all(&handler_dir)
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let entry = language.entry_file();
    let files: Vec<(String, String)> = vec![
        ("handler.toml".into(), handler_toml),
        (entry.into(), source.to_string()),
        ("README.md".into(), format!("# {name}\n\n{description}\n")),
        (
            "test_input.json".into(),
            body["test_input"]
                .as_object()
                .map(|_| body["test_input"].to_string())
                .unwrap_or_else(|| "{}\n".into()),
        ),
        (
            "test_output.json".into(),
            body["test_output"]
                .as_object()
                .map(|_| body["test_output"].to_string())
                .unwrap_or_else(|| "{}\n".into()),
        ),
    ];
    let mut written = Vec::new();
    for (file, content) in &files {
        std::fs::write(handler_dir.join(file), content)
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        written.push(format!("{dir_rel}/{file}"));
    }
    let git_status = git_ok(Some(&worktree), &["status", "--porcelain"])
        .await
        .unwrap_or_default();
    Ok((
        StatusCode::CREATED,
        json!({
            "repo_id": id,
            "handler_key": handler_key,
            "branch": branch,
            "path": dir_rel,
            "worktree_path": worktree.to_string_lossy(),
            "files": written,
            "git_status": git_status,
            "pushed": false,
            "committed": false,
        }),
    ))
}

// ---------- local <-> remote: remote/push/commit/merge ----------

/// POST /api/v1/handler-repos/{id}/remote {url} — set origin and
/// fetch. Never pushes, never merges.
pub async fn set_remote(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let repo = owned_repo(&st, &owner_id, &id).await?;
    let url = body["url"].as_str().unwrap_or("").trim().to_string();
    validate_git_source(&url).map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    let dir = clone_path_of(&repo)
        .filter(|d| d.join(".git").exists())
        .ok_or_else(|| err(StatusCode::CONFLICT, "repo clone is missing"))?;
    let has_origin = git_ok(Some(&dir), &["remote", "get-url", "origin"])
        .await
        .is_ok_and(|u| !u.is_empty());
    if has_origin {
        git_ok(Some(&dir), &["remote", "set-url", "origin", &url])
            .await
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    } else {
        git_ok(Some(&dir), &["remote", "add", "origin", &url])
            .await
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    }
    update_repo(&st, &id, &[("remote_url", json!(url))]).await?;
    // Fetch (empty remotes fetch cleanly). Fetch failure is
    // recorded, not fatal: the remote is configured either way.
    let fetch = git(Some(&dir), &["fetch", "origin"], GIT_TIMEOUT).await;
    match fetch {
        Ok(out) if out.success => {
            let _ = update_repo(&st, &id, &[("last_error", Value::Null)]).await;
        }
        Ok(out) => {
            let _ = update_repo(
                &st,
                &id,
                &[(
                    "last_error",
                    json!(format!("fetch failed: {}", truncate(&out.stderr, 1000))),
                )],
            )
            .await;
        }
        Err(e) => {
            let _ = update_repo(&st, &id, &[("last_error", json!(e))]).await;
        }
    }
    let repo = repo_row(&st, &id).await?.unwrap_or(repo);
    Ok(Json(repo_view(&st, &repo).await).into_response())
}

async fn require_clean(repo: &Value) -> Result<PathBuf, ApiError> {
    let dir = clone_path_of(repo)
        .filter(|d| d.join(".git").exists())
        .ok_or_else(|| err(StatusCode::CONFLICT, "repo clone is missing"))?;
    if dir.join(".git/MERGE_HEAD").exists() {
        return Err(err(
            StatusCode::CONFLICT,
            "a merge is in progress; resolve or abort it first",
        ));
    }
    let status = git_ok(Some(&dir), &["status", "--porcelain"])
        .await
        .unwrap_or_default();
    if !status.trim().is_empty() {
        return Err(err(
            StatusCode::CONFLICT,
            format!(
                "working tree is dirty; commit local changes first \
                 (POST /handler-repos/{{id}}/commit): {}",
                truncate(status.trim(), 500)
            ),
        ));
    }
    Ok(dir)
}

/// POST /api/v1/handler-repos/{id}/commit {message} — commit local
/// working-tree changes (explicit user action; the dirty-state
/// remedy before merge/push).
pub async fn commit_local(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let repo = owned_repo(&st, &owner_id, &id).await?;
    let dir = clone_path_of(&repo)
        .filter(|d| d.join(".git").exists())
        .ok_or_else(|| err(StatusCode::CONFLICT, "repo clone is missing"))?;
    if dir.join(".git/MERGE_HEAD").exists() {
        return Err(err(
            StatusCode::CONFLICT,
            "a merge is in progress; resolve or abort it first",
        ));
    }
    let message = body["message"]
        .as_str()
        .map(str::trim)
        .filter(|m| !m.is_empty() && m.len() <= 500)
        .unwrap_or("Update handlers")
        .to_string();
    ensure_git_identity(&dir).await;
    git_ok(Some(&dir), &["add", "-A"])
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let staged = git_ok(Some(&dir), &["diff", "--cached", "--name-only"])
        .await
        .unwrap_or_default();
    if staged.trim().is_empty() {
        return Err(err(StatusCode::CONFLICT, "nothing to commit"));
    }
    git_ok(Some(&dir), &["commit", "-m", &message])
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let head = git_ok(Some(&dir), &["rev-parse", "HEAD"])
        .await
        .unwrap_or_default();
    // Explicit user commit on the local registry activates like an
    // explicit merge; cloned repos keep confirm-flow semantics.
    let mut activated = false;
    let mut diff = Value::Null;
    if is_local(&repo) {
        match activate_commit(&st, &repo, &head).await {
            Ok(d) => {
                activated = true;
                diff = d;
            }
            Err(errors) => {
                let _ = update_repo(
                    &st,
                    &id,
                    &[
                        ("status", json!("error")),
                        (
                            "last_error",
                            json!(format!(
                                "committed {head} but handler validation failed: {}",
                                errors.join("; ")
                            )),
                        ),
                    ],
                )
                .await;
            }
        }
    }
    let repo = repo_row(&st, &id).await?.unwrap_or(repo);
    Ok(Json(json!({
        "repo": repo_view(&st, &repo).await,
        "commit": head,
        "activated": activated,
        "diff": diff,
    }))
    .into_response())
}

/// POST /api/v1/handler-repos/{id}/push {confirm:true} — explicit,
/// user-confirmed push only (empty remote or fast-forward ahead).
/// Never force, never automatic.
pub async fn push_repo(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let repo = owned_repo(&st, &owner_id, &id).await?;
    if body["confirm"] != json!(true) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "push requires {\"confirm\": true} (explicit user confirmation)",
        ));
    }
    let dir = require_clean(&repo).await?;
    let has_origin = git_ok(Some(&dir), &["remote", "get-url", "origin"])
        .await
        .is_ok_and(|u| !u.is_empty());
    if !has_origin {
        return Err(err(
            StatusCode::CONFLICT,
            "no origin remote configured; set one first",
        ));
    }
    let branch = repo["branch"].as_str().unwrap_or("main").to_string();
    // Refresh remote state before deciding fast-forwardability.
    let _ = git(Some(&dir), &["fetch", "origin"], GIT_TIMEOUT).await;
    let status = git_status_fields(&repo).await;
    if status["behind"].as_i64().unwrap_or(0) > 0 {
        return Err(err(
            StatusCode::CONFLICT,
            "remote has commits local does not; merge first (push is never forced)",
        ));
    }
    let refspec = format!("HEAD:refs/heads/{branch}");
    let out = git(Some(&dir), &["push", "origin", &refspec], GIT_TIMEOUT)
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, e))?;
    if !out.success {
        return Err(err(
            StatusCode::BAD_GATEWAY,
            format!("git push failed: {}", truncate(&out.stderr, 1000)),
        ));
    }
    let _ = git(Some(&dir), &["fetch", "origin"], GIT_TIMEOUT).await;
    let repo = repo_row(&st, &id).await?.unwrap_or(repo);
    Ok(Json(json!({
        "repo": repo_view(&st, &repo).await,
        "pushed": true,
        "branch": branch,
    }))
    .into_response())
}

#[derive(Debug, Clone)]
struct MergeConflict {
    path: String,
    handler_key: Option<String>,
    local: Value,
    remote: Value,
}

impl MergeConflict {
    fn to_json(&self) -> Value {
        json!({
            "path": self.path,
            "handler_key": self.handler_key,
            "kind": if self.handler_key.is_some() { "handler" } else { "file" },
            "local": self.local,
            "remote": self.remote,
        })
    }
}

async fn handler_side_info(dir: &FsPath, commit: &str, handler_dir: &str) -> Value {
    let toml = show_file(dir, commit, &format!("{handler_dir}/handler.toml"))
        .await
        .unwrap_or_default();
    if toml.is_empty() {
        return Value::Null;
    }
    match parse_handler_toml(&toml, handler_dir) {
        Ok(spec) => {
            let source = show_file(dir, commit, &format!("{handler_dir}/{}", spec.entry))
                .await
                .unwrap_or_default();
            json!({
                "version": spec.version,
                "hash": source_hash(&source, &toml),
                "language": spec.language,
            })
        }
        Err(_) => json!({"version": Value::Null, "hash": Value::Null, "invalid": true}),
    }
}

/// Detect merge conflicts before committing: handler paths changed
/// on both sides (or present on both sides of unrelated histories)
/// with differing content, plus non-handler files changed on both
/// sides. Never a silent overwrite.
async fn detect_conflicts(dir: &FsPath, local: &str, remote: &str) -> Vec<MergeConflict> {
    let base = git_ok(Some(dir), &["merge-base", local, remote])
        .await
        .unwrap_or_default();
    let changed = |from: &str, to: &str| {
        let dir = dir.to_path_buf();
        let from = from.to_string();
        let to = to.to_string();
        async move {
            if from.is_empty() {
                // Unrelated: everything on this side counts.
                list_tree_files(&dir, &to, "").await
            } else {
                git_ok(Some(&dir), &["diff", "--name-only", &from, &to])
                    .await
                    .unwrap_or_default()
                    .lines()
                    .map(str::to_string)
                    .filter(|l| !l.is_empty())
                    .collect()
            }
        }
    };
    let local_changed: HashSet<String> = changed(&base, local).await.into_iter().collect();
    let remote_changed: HashSet<String> = changed(&base, remote).await.into_iter().collect();
    let both: Vec<String> = local_changed
        .intersection(&remote_changed)
        .cloned()
        .collect();
    // Group handler-dir files; the rest are plain file conflicts.
    let mut handler_dirs: HashSet<String> = HashSet::new();
    let mut file_conflicts: Vec<String> = Vec::new();
    for file in &both {
        let parts: Vec<&str> = file.split('/').collect();
        // Handler dir = handlers/<...>/<name>; find via handler.toml
        // presence on either side, approximated by trimming the
        // last segment when the parent looks like a handler dir.
        let mut grouped = false;
        if parts.first() == Some(&"handlers") && parts.len() >= 4 {
            // Walk up: the handler dir is the deepest ancestor
            // containing handler.toml on either side.
            for depth in (3..parts.len()).rev() {
                let candidate = parts[..depth].join("/");
                let has_local = show_file(dir, local, &format!("{candidate}/handler.toml"))
                    .await
                    .is_ok();
                let has_remote = show_file(dir, remote, &format!("{candidate}/handler.toml"))
                    .await
                    .is_ok();
                if has_local || has_remote {
                    handler_dirs.insert(candidate);
                    grouped = true;
                    break;
                }
            }
        }
        if !grouped {
            file_conflicts.push(file.clone());
        }
    }
    let mut conflicts = Vec::new();
    let mut dirs: Vec<String> = handler_dirs.into_iter().collect();
    dirs.sort();
    for handler_dir in dirs {
        let local_info = handler_side_info(dir, local, &handler_dir).await;
        let remote_info = handler_side_info(dir, remote, &handler_dir).await;
        // Identical content both sides is not a conflict.
        if local_info["hash"] == remote_info["hash"] && !local_info["hash"].is_null() {
            continue;
        }
        let handler_key = handler_key_for_path(&handler_dir).map(|(k, _, _)| k).ok();
        conflicts.push(MergeConflict {
            path: handler_dir,
            handler_key,
            local: local_info,
            remote: remote_info,
        });
    }
    file_conflicts.sort();
    for file in file_conflicts {
        // Identical blob both sides merges cleanly in git.
        let local_blob = show_file(dir, local, &file).await.unwrap_or_default();
        let remote_blob = show_file(dir, remote, &file).await.unwrap_or_default();
        if local_blob == remote_blob {
            continue;
        }
        conflicts.push(MergeConflict {
            path: file,
            handler_key: None,
            local: json!({"present": !local_blob.is_empty()}),
            remote: json!({"present": !remote_blob.is_empty()}),
        });
    }
    conflicts
}

async fn activate_after_merge(st: &AppState, repo: &Value, kind: &str) -> ApiResult {
    let dir = clone_path_of(repo).unwrap_or_default();
    let head = git_ok(Some(&dir), &["rev-parse", "HEAD"])
        .await
        .unwrap_or_default();
    match activate_commit(st, repo, &head).await {
        Ok(diff) => {
            let repo = repo_row(st, repo["id"].as_str().unwrap_or(""))
                .await?
                .unwrap_or_else(|| repo.clone());
            Ok(Json(json!({
                "repo": repo_view(st, &repo).await,
                "merged": true,
                "kind": kind,
                "commit": head,
                "activated": true,
                "diff": diff,
            }))
            .into_response())
        }
        Err(errors) => {
            // Merge landed; activation did not. Previous current
            // entries stay active; the error is visible.
            let _ = update_repo(
                st,
                repo["id"].as_str().unwrap_or(""),
                &[
                    ("status", json!("error")),
                    (
                        "last_error",
                        json!(format!(
                            "merged {head} but handler validation failed: {}",
                            errors.join("; ")
                        )),
                    ),
                ],
            )
            .await;
            let repo = repo_row(st, repo["id"].as_str().unwrap_or(""))
                .await?
                .unwrap_or_else(|| repo.clone());
            Ok(Json(json!({
                "repo": repo_view(st, &repo).await,
                "merged": true,
                "kind": kind,
                "commit": head,
                "activated": false,
                "error": format!("handler validation failed: {}", errors.join("; ")),
                "diff": Value::Null,
            }))
            .into_response())
        }
    }
}

/// POST /api/v1/handler-repos/{id}/merge {strategy?} — explicit
/// merge of origin/<branch>: fast-forward when behind, merge
/// commit when diverged, --allow-unrelated-histories when
/// unrelated. Handler-path conflicts are detected before the merge
/// is committed and returned for resolution; the merge stays in
/// progress (abortable) until resolved. A successful explicit
/// merge activates handlers at the merged commit (the merge +
/// conflict resolution is the review) and returns the diff.
pub async fn merge_repo(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
    body: Option<Json<Value>>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let repo = owned_repo(&st, &owner_id, &id).await?;
    if let Some(strategy) = body
        .as_ref()
        .and_then(|Json(b)| b["strategy"].as_str())
        .filter(|s| !s.is_empty())
    {
        if !matches!(strategy, "auto" | "ff" | "merge") {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "strategy must be auto|ff|merge",
            ));
        }
    }
    let dir = clone_path_of(&repo)
        .filter(|d| d.join(".git").exists())
        .ok_or_else(|| err(StatusCode::CONFLICT, "repo clone is missing"))?;
    if dir.join(".git/MERGE_HEAD").exists() {
        // Already merging: report the conflict state again.
        let local = git_ok(Some(&dir), &["rev-parse", "HEAD"])
            .await
            .unwrap_or_default();
        let remote = git_ok(Some(&dir), &["rev-parse", "MERGE_HEAD"])
            .await
            .unwrap_or_default();
        let conflicts = detect_conflicts(&dir, &local, &remote).await;
        return Ok((
            StatusCode::CONFLICT,
            Json(json!({
                "repo": repo_view(&st, &repo).await,
                "merged": false,
                "status": "conflict",
                "conflicts": conflicts.iter().map(|c| c.to_json()).collect::<Vec<_>>(),
            })),
        )
            .into_response());
    }
    let dir = require_clean(&repo).await?;
    let has_origin = git_ok(Some(&dir), &["remote", "get-url", "origin"])
        .await
        .is_ok_and(|u| !u.is_empty());
    if !has_origin {
        return Err(err(StatusCode::CONFLICT, "no origin remote configured"));
    }
    let _ = git(Some(&dir), &["fetch", "origin"], GIT_TIMEOUT).await;
    let branch = repo["branch"].as_str().unwrap_or("main").to_string();
    let remote_ref = format!("refs/remotes/origin/{branch}");
    let remote = git_ok(Some(&dir), &["rev-parse", "--verify", "-q", &remote_ref])
        .await
        .unwrap_or_default();
    if remote.is_empty() {
        return Err(err(
            StatusCode::CONFLICT,
            "remote branch does not exist yet (empty remote? push first)",
        ));
    }
    let local = git_ok(Some(&dir), &["rev-parse", "HEAD"])
        .await
        .unwrap_or_default();
    let status = git_status_fields(&repo).await;
    let ahead = status["ahead"].as_i64().unwrap_or(0);
    let behind = status["behind"].as_i64().unwrap_or(0);
    let unrelated = status["unrelated"].as_bool().unwrap_or(false);
    if behind == 0 && !unrelated {
        // Up to date; still activate HEAD if registry lags (e.g.
        // manual commits on the local repo).
        if repo["current_commit"].as_str() != Some(local.as_str()) && is_local(&repo) {
            return activate_after_merge(&st, &repo, "up_to_date").await;
        }
        return Ok(Json(json!({
            "repo": repo_view(&st, &repo).await,
            "merged": false,
            "status": "up_to_date",
            "commit": local,
        }))
        .into_response());
    }
    ensure_git_identity(&dir).await;
    if ahead == 0 && !unrelated {
        git_ok(Some(&dir), &["merge", "--ff-only", &remote_ref])
            .await
            .map_err(|e| err(StatusCode::CONFLICT, e))?;
        return activate_after_merge(&st, &repo, "fast_forward").await;
    }
    // Diverged or unrelated: detect conflicts first, then start
    // the merge without committing.
    let conflicts = detect_conflicts(&dir, &local, &remote).await;
    let mut args: Vec<&str> = vec!["merge", "--no-commit", "--no-ff"];
    if unrelated {
        args.push("--allow-unrelated-histories");
    }
    args.push(&remote_ref);
    let out = git(Some(&dir), &args, GIT_TIMEOUT)
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let unmerged = git_ok(Some(&dir), &["diff", "--name-only", "--diff-filter=U"])
        .await
        .unwrap_or_default();
    if !conflicts.is_empty() || !unmerged.trim().is_empty() {
        // Leave the merge in progress for resolve/abort. If git
        // somehow auto-merged everything we flagged, still require
        // explicit resolution before committing.
        let mut all = conflicts;
        if all.is_empty() {
            for file in unmerged.lines().filter(|l| !l.is_empty()) {
                all.push(MergeConflict {
                    path: file.to_string(),
                    handler_key: None,
                    local: json!({"present": true}),
                    remote: json!({"present": true}),
                });
            }
        }
        return Ok((
            StatusCode::CONFLICT,
            Json(json!({
                "repo": repo_view(&st, &repo).await,
                "merged": false,
                "status": "conflict",
                "unrelated": unrelated,
                "conflicts": all.iter().map(|c| c.to_json()).collect::<Vec<_>>(),
                "resolve": format!("/api/v1/handler-repos/{id}/merge/resolve"),
                "abort": format!("/api/v1/handler-repos/{id}/merge/abort"),
            })),
        )
            .into_response());
    }
    if !out.success {
        let _ = git_ok(Some(&dir), &["merge", "--abort"]).await;
        return Err(err(
            StatusCode::CONFLICT,
            format!("git merge failed: {}", truncate(&out.stderr, 1000)),
        ));
    }
    git_ok(Some(&dir), &["commit", "--no-edit"])
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    activate_after_merge(
        &st,
        &repo,
        if unrelated {
            "unrelated_merge"
        } else {
            "merge"
        },
    )
    .await
}

/// Materialize `path` (file or directory) from `commit` into the
/// working tree + index, or remove it when absent on that side.
async fn materialize_from(dir: &FsPath, commit: &str, path: &str) -> Result<(), String> {
    let files = list_tree_files(dir, commit, path).await;
    let target = dir.join(path);
    if files.is_empty() {
        // Absent on the chosen side: remove working tree + index.
        if target.is_dir() {
            let _ = std::fs::remove_dir_all(&target);
        } else if target.exists() {
            let _ = std::fs::remove_file(&target);
        }
        let _ = git_ok(
            Some(dir),
            &["rm", "-r", "--cached", "--ignore-unmatch", path],
        )
        .await;
        let _ = git_ok(Some(dir), &["add", "-A", path]).await;
        return Ok(());
    }
    if target.is_dir() {
        let _ = std::fs::remove_dir_all(&target);
    }
    for file in &files {
        let content = show_file(dir, commit, file).await?;
        let dest = dir.join(file);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(&dest, content).map_err(|e| e.to_string())?;
    }
    git_ok(Some(dir), &["add", "-A", path]).await?;
    Ok(())
}

/// POST /api/v1/handler-repos/{id}/merge/resolve
/// {resolutions: {path: "local"|"remote"|"both"}} — "both" keeps
/// the local handler at its path and the remote handler under a
/// `-remote` name suffix (its handler key changes accordingly,
/// e.g. ...word_count_remote). Commits the merge and activates.
pub async fn resolve_merge(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let repo = owned_repo(&st, &owner_id, &id).await?;
    let dir = clone_path_of(&repo)
        .filter(|d| d.join(".git").exists())
        .ok_or_else(|| err(StatusCode::CONFLICT, "repo clone is missing"))?;
    if !dir.join(".git/MERGE_HEAD").exists() {
        return Err(err(StatusCode::CONFLICT, "no merge in progress"));
    }
    let resolutions = body["resolutions"]
        .as_object()
        .ok_or_else(|| err(StatusCode::BAD_REQUEST, "resolutions object is required"))?
        .clone();
    let local = git_ok(Some(&dir), &["rev-parse", "HEAD"])
        .await
        .unwrap_or_default();
    let remote = git_ok(Some(&dir), &["rev-parse", "MERGE_HEAD"])
        .await
        .unwrap_or_default();
    let conflicts = detect_conflicts(&dir, &local, &remote).await;
    // Also cover any unmerged files detection grouped away.
    let unmerged = git_ok(Some(&dir), &["diff", "--name-only", "--diff-filter=U"])
        .await
        .unwrap_or_default();
    let mut paths: Vec<MergeConflict> = conflicts;
    for file in unmerged.lines().filter(|l| !l.is_empty()) {
        if !paths
            .iter()
            .any(|c| file == c.path || file.starts_with(&format!("{}/", c.path)))
        {
            paths.push(MergeConflict {
                path: file.to_string(),
                handler_key: None,
                local: json!({"present": true}),
                remote: json!({"present": true}),
            });
        }
    }
    let mut missing = Vec::new();
    for conflict in &paths {
        match resolutions.get(&conflict.path).and_then(|v| v.as_str()) {
            Some("local") | Some("remote") => {}
            Some("both") if conflict.handler_key.is_some() => {}
            Some(other) => {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "resolution for {} must be local|remote{} (got {other:?})",
                        conflict.path,
                        if conflict.handler_key.is_some() {
                            "|both"
                        } else {
                            ""
                        }
                    ),
                ))
            }
            None => missing.push(conflict.path.clone()),
        }
    }
    if !missing.is_empty() {
        return Ok((
            StatusCode::CONFLICT,
            Json(json!({
                "repo": repo_view(&st, &repo).await,
                "merged": false,
                "status": "conflict",
                "conflicts": paths.iter().map(|c| c.to_json()).collect::<Vec<_>>(),
                "missing_resolutions": missing,
            })),
        )
            .into_response());
    }
    for conflict in &paths {
        let choice = resolutions[&conflict.path].as_str().unwrap_or("local");
        match choice {
            "local" => materialize_from(&dir, &local, &conflict.path)
                .await
                .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?,
            "remote" => materialize_from(&dir, &remote, &conflict.path)
                .await
                .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?,
            "both" => {
                // Local stays; remote lands under <name>-remote.
                materialize_from(&dir, &local, &conflict.path)
                    .await
                    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
                let renamed = format!("{}-remote", conflict.path);
                if dir.join(&renamed).exists() {
                    return Err(err(
                        StatusCode::CONFLICT,
                        format!("renamed handler path {renamed} already exists"),
                    ));
                }
                let remote_files = list_tree_files(&dir, &remote, &conflict.path).await;
                for file in &remote_files {
                    let content = show_file(&dir, &remote, file)
                        .await
                        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
                    let rel = file
                        .strip_prefix(&format!("{}/", conflict.path))
                        .unwrap_or(file);
                    let dest = dir.join(&renamed).join(rel);
                    if let Some(parent) = dest.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    std::fs::write(&dest, content)
                        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                }
                git_ok(Some(&dir), &["add", "-A", &renamed])
                    .await
                    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            }
            _ => unreachable!(),
        }
    }
    let remaining = git_ok(Some(&dir), &["diff", "--name-only", "--diff-filter=U"])
        .await
        .unwrap_or_default();
    if !remaining.trim().is_empty() {
        return Ok((
            StatusCode::CONFLICT,
            Json(json!({
                "repo": repo_view(&st, &repo).await,
                "merged": false,
                "status": "conflict",
                "remaining_unmerged": remaining.lines().collect::<Vec<_>>(),
            })),
        )
            .into_response());
    }
    ensure_git_identity(&dir).await;
    git_ok(Some(&dir), &["commit", "--no-edit"])
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    activate_after_merge(&st, &repo, "merge_resolved").await
}

/// POST /api/v1/handler-repos/{id}/merge/abort
pub async fn abort_merge(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let repo = owned_repo(&st, &owner_id, &id).await?;
    let dir = clone_path_of(&repo)
        .filter(|d| d.join(".git").exists())
        .ok_or_else(|| err(StatusCode::CONFLICT, "repo clone is missing"))?;
    if !dir.join(".git/MERGE_HEAD").exists() {
        return Err(err(StatusCode::CONFLICT, "no merge in progress"));
    }
    git_ok(Some(&dir), &["merge", "--abort"])
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let repo = repo_row(&st, &id).await?.unwrap_or(repo);
    Ok(Json(json!({
        "repo": repo_view(&st, &repo).await,
        "merged": false,
        "status": "aborted",
    }))
    .into_response())
}

// ---------- script execution ----------

use raxor_workflow::template::HandlerFailure;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn failure(class: &str, message: impl Into<String>, retryable: bool) -> HandlerFailure {
    HandlerFailure {
        error_class: class.into(),
        message: message.into(),
        retryable,
    }
}

async fn interpreter_version(language: ScriptLanguage) -> String {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<HashMap<&'static str, String>>> =
        std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    if let Some(v) = cache.lock().unwrap().get(language.as_str()) {
        return v.clone();
    }
    let version = match tokio::process::Command::new(language.interpreter())
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .await
    {
        Ok(out) => {
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            text.lines().next().unwrap_or("unknown").trim().to_string()
        }
        Err(_) => "unknown".to_string(),
    };
    cache
        .lock()
        .unwrap()
        .insert(language.as_str(), version.clone());
    version
}

/// Execute a pinned script handler transition. Input precedence:
/// input-token object fields < run params < transition args (args
/// win). The script receives the envelope on stdin:
/// {input, args, params, inputs:{place:payload}, context:{...}}.
/// Stdout must be a single JSON value (non-objects wrap as
/// {value}); the `_script_handler` anchor records interpreter,
/// language, commit, and source hash.
pub(crate) async fn execute_script_handler(
    st: &AppState,
    run_id: &str,
    claim: &Claim,
    params: &Value,
) -> Result<Value, HandlerFailure> {
    let transition: &TemplateTransition = &claim.transition;
    let pin = transition.handler_pin.clone().ok_or_else(|| {
        failure(
            "validation",
            format!(
                "script handler {} has no handler_pin; template must be re-saved \
                 against the current registry",
                transition.handler_key
            ),
            false,
        )
    })?;
    let run = fetch_one(
        &st.pool,
        "SELECT owner_id, conversation_id, workspace_id, worktree_id \
         FROM workflow_runs WHERE id = ?",
        &[json!(run_id)],
    )
    .await
    .map_err(|e| failure("internal", e.to_string(), false))?
    .ok_or_else(|| failure("validation", "workflow run not found", false))?;
    let owner_id = run["owner_id"].as_str().unwrap_or("").to_string();
    let entry = fetch_one(
        &st.pool,
        "SELECT * FROM handler_entries WHERE repo_id = ? AND handler_key = ? \
         AND commit_sha = ? AND source_hash = ? \
         AND (owner_id = ? OR owner_id = 'system')",
        &[
            json!(pin.registry_id),
            json!(transition.handler_key),
            json!(pin.commit_sha),
            json!(pin.source_hash),
            json!(owner_id),
        ],
    )
    .await
    .map_err(|e| failure("internal", e.to_string(), false))?
    .ok_or_else(|| {
        failure(
            "handler_pin_mismatch",
            format!(
                "pinned handler entry {}@{} (registry {}, hash {}) is not stored; \
                 refusing to substitute another version",
                transition.handler_key, pin.commit_sha, pin.registry_id, pin.source_hash
            ),
            false,
        )
    })?;
    let spec = entry_spec(&entry)
        .ok_or_else(|| failure("internal", "stored handler spec is unreadable", false))?;
    if spec.version != pin.version || spec.schema_version != transition.handler_schema_version {
        return Err(failure(
            "handler_pin_mismatch",
            format!(
                "pinned version/schema ({} v{}) does not match stored entry ({} v{})",
                pin.version, transition.handler_schema_version, spec.version, spec.schema_version
            ),
            false,
        ));
    }
    let retryable = |class: &str| spec.retryable_error_classes.iter().any(|c| c == class);

    // Build merged input: tokens < params < args.
    let mut input = Map::new();
    for (_, payload) in claim.inputs.iter().chain(claim.read_inputs.iter()) {
        if let Some(obj) = payload.as_object() {
            for (k, v) in obj {
                input.insert(k.clone(), v.clone());
            }
        }
    }
    if let Some(obj) = params.as_object() {
        for (k, v) in obj {
            input.insert(k.clone(), v.clone());
        }
    }
    if let Some(obj) = transition.args.as_object() {
        for (k, v) in obj {
            input.insert(k.clone(), v.clone());
        }
    }
    let input = Value::Object(input);
    if let Err(errors) = validate_against_schema(&spec.input_schema, &input) {
        return Err(failure(
            "validation",
            format!(
                "script handler {} input failed schema validation: {}",
                spec.handler_key,
                errors.join("; ")
            ),
            false,
        ));
    }

    // Workspace cwd grant.
    let workspace_root = if spec.permissions.workspace != WorkspacePermission::None {
        Some(crate::workflows::workspace_root_for_run(st, run_id).await?)
    } else {
        None
    };

    // Durable approval gate for mutating/workspace-write/external.
    // Wave B: a dry run executes only local effects inside the
    // sandbox snapshot (external/network handlers were mocked by
    // the dry-run gate before reaching here), and launching the
    // dry run is the user's approval for those sandbox writes —
    // parking on a second approval would never settle the run.
    let dry_run = crate::dry_run::is_dry_run(st, run_id).await;
    let mut approval_id: Option<String> = None;
    // publish=false on a publish handler/transition is a no-op:
    // never park it on approval (sole-execution runs publish
    // nothing and must settle without a gate).
    let no_gate = publish_disabled_no_gate(&spec.handler_key, &transition.key, &input);
    if spec.requires_approval() && !dry_run && !no_gate {
        let existing = fetch_one(
            &st.pool,
            "SELECT * FROM approvals WHERE transition_execution_id = ? \
             AND capability = 'script_handler' ORDER BY created_at DESC LIMIT 1",
            &[json!(claim.execution_id)],
        )
        .await
        .map_err(|e| failure("internal", e.to_string(), false))?;
        let gate_id = match &existing {
            Some(row) if row["status"] == "approved" => {
                approval_id = row["id"].as_str().map(str::to_string);
                None
            }
            Some(row) if row["status"] == "denied" => {
                return Err(failure(
                    "approval_denied",
                    format!(
                        "approval for mutating script handler {} was denied",
                        spec.handler_key
                    ),
                    false,
                ));
            }
            Some(row) if row["status"] == "pending" => row["id"].as_str().map(str::to_string),
            _ => {
                let id = new_id();
                crate::db::execute(
                    &st.pool,
                    "INSERT INTO approvals (id, conversation_id, workflow_run_id, \
                     task_id, transition_execution_id, capability, target_json, \
                     workspace_id, worktree_id, status, policy_revision, created_at) \
                     VALUES (?,?,?,?,?,'script_handler',?,?,?,'pending',1,?)",
                    &[
                        json!(id),
                        run["conversation_id"].clone(),
                        json!(run_id),
                        json!(claim.task_id),
                        json!(claim.execution_id),
                        json!(json!({
                            "handler_key": spec.handler_key,
                            "handler_pin": pin,
                            "transition_key": transition.key,
                            "mutating": spec.mutating,
                            "effect_class": spec.effect_class,
                            "permissions": spec.permissions,
                            "language": spec.language,
                            "defaultGrantScope": "capability",
                            "scopeOptions": crate::bridge::grant_scope_options(
                                "script_handler", None, None, None),
                        })
                        .to_string()),
                        run["workspace_id"].clone(),
                        run["worktree_id"].clone(),
                        json!(now_rfc3339()),
                    ],
                )
                .await
                .map_err(|e| failure("internal", e.to_string(), false))?;
                Some(id)
            }
        };
        if let Some(gate_id) = gate_id {
            approval_id = Some(gate_id.clone());
            let outcome = crate::workflows::wait_for_gate(
                st,
                run_id,
                claim,
                "",
                "approval",
                &gate_id,
                Instant::now() + APPROVAL_WAIT,
                None,
            )
            .await;
            match outcome {
                GateWait::Approved => {}
                GateWait::Denied => {
                    return Err(failure(
                        "approval_denied",
                        format!(
                            "approval for mutating script handler {} was denied",
                            spec.handler_key
                        ),
                        false,
                    ))
                }
                GateWait::Cancelled => {
                    return Err(failure("cancelled", "workflow run cancelled", false))
                }
                GateWait::TimedOut => {
                    return Err(failure(
                        "approval_timeout",
                        format!("approval for script handler {} timed out", spec.handler_key),
                        false,
                    ))
                }
            }
        }
    }

    // Materialize source from the stored snapshot, content-addressed
    // by source_hash — never executed from a repo working tree.
    let cache_dir = st.cfg.lake_dir.join("handler-cache").join(&pin.source_hash);
    std::fs::create_dir_all(&cache_dir).map_err(|e| failure("internal", e.to_string(), false))?;
    let script_path = cache_dir.join(&spec.entry);
    if !script_path.exists() {
        let tmp = cache_dir.join(format!(".tmp-{}", new_id()));
        std::fs::write(&tmp, entry["source_text"].as_str().unwrap_or(""))
            .map_err(|e| failure("internal", e.to_string(), false))?;
        let _ = std::fs::rename(&tmp, &script_path);
    }

    // cwd: bound workspace, else isolated temp dir (cleaned after).
    let temp_dir = st
        .cfg
        .lake_dir
        .join("handler-tmp")
        .join(format!("{}-{}", claim.execution_id, claim.attempt));
    std::fs::create_dir_all(&temp_dir).map_err(|e| failure("internal", e.to_string(), false))?;
    let cwd = workspace_root.clone().unwrap_or_else(|| temp_dir.clone());

    let inputs_obj: Map<String, Value> = claim
        .inputs
        .iter()
        .map(|(place, payload)| (place.clone(), payload.clone()))
        .collect();
    let envelope = json!({
        "input": input,
        "args": transition.args,
        "params": params,
        "inputs": Value::Object(inputs_obj),
        "context": {
            "workflow_run_id": run_id,
            "transition_key": transition.key,
            "attempt": claim.attempt,
            "handler_key": spec.handler_key,
            "workspace_root": workspace_root.as_ref().map(|p| p.to_string_lossy().to_string()),
            "dry_run": dry_run,
        },
    });

    let timeout_ms = spec.effective_timeout_ms(transition.timeout_ms);
    let max_output = spec.effective_max_output_bytes() as usize;
    let result = run_script_process(
        st,
        run_id,
        &spec,
        &script_path,
        &cwd,
        &temp_dir,
        &envelope,
        timeout_ms,
        max_output,
        &pin,
        claim,
        workspace_root.as_deref(),
        dry_run,
    )
    .await;
    let _ = std::fs::remove_dir_all(&temp_dir);
    let (output, sandbox_summary) = result.map_err(|mut f| {
        if retryable(&f.error_class) {
            f.retryable = true;
        }
        f
    })?;

    let mut output = if output.is_object() {
        output
    } else {
        json!({ "value": output })
    };
    if let Err(errors) = validate_against_schema(&spec.output_schema, &output) {
        return Err(failure(
            "script_output_invalid",
            format!(
                "script handler {} output failed schema validation: {}",
                spec.handler_key,
                errors.join("; ")
            ),
            retryable("script_output_invalid"),
        ));
    }
    if let Some(obj) = output.as_object_mut() {
        obj.insert(
            "_script_handler".into(),
            json!({
                "handler_key": spec.handler_key,
                "registry_id": pin.registry_id,
                "version": pin.version,
                "schema_version": spec.schema_version,
                "language": spec.language,
                "interpreter": spec.language.interpreter(),
                "interpreter_version": interpreter_version(spec.language).await,
                "commit_sha": pin.commit_sha,
                "source_hash": pin.source_hash,
                "approval_id": approval_id,
                "sandbox": sandbox_summary,
            }),
        );
    }
    Ok(output)
}

#[allow(clippy::too_many_arguments)]
async fn run_script_process(
    st: &AppState,
    run_id: &str,
    spec: &ScriptHandlerSpec,
    script_path: &FsPath,
    cwd: &FsPath,
    home_dir: &FsPath,
    envelope: &Value,
    timeout_ms: u64,
    max_output: usize,
    pin: &HandlerPin,
    claim: &Claim,
    workspace_root: Option<&FsPath>,
    dry_run: bool,
) -> Result<(Value, Value), HandlerFailure> {
    // Env allowlist: executor base (PATH/LANG/TZ/...) + the
    // declared vars below. Wave B: declared env vars (often
    // credential-bearing) are never copied into a dry-run
    // process. RSI R4: spawn through the sandboxed executor —
    // declared `permissions.network`/`workspace` become the
    // enforced allowlist under a sandboxed backend, and an
    // unavailable required sandbox fails closed with
    // `sandbox_unavailable` instead of running unsandboxed.
    let (mut declared_env, secret_values) =
        build_handler_env(spec, dry_run, |name| std::env::var(name).ok())
            .map_err(|e| failure("validation", e, false))?;
    declared_env.push(("HOME".into(), home_dir.to_string_lossy().to_string()));
    declared_env.push(("PYTHONDONTWRITEBYTECODE".into(), "1".into()));
    declared_env.push(("RAXOR_WORKFLOW_RUN_ID".into(), run_id.to_string()));
    declared_env.push(("RAXOR_TRANSITION_KEY".into(), claim.transition.key.clone()));
    declared_env.push(("RAXOR_ATTEMPT".into(), claim.attempt.to_string()));
    declared_env.push(("RAXOR_HANDLER_KEY".into(), spec.handler_key.clone()));
    declared_env.push(("RAXOR_HANDLER_COMMIT".into(), pin.commit_sha.clone()));
    declared_env.push(("RAXOR_HANDLER_SOURCE_HASH".into(), pin.source_hash.clone()));
    declared_env.push((
        "RAXOR_DRY_RUN".into(),
        if dry_run { "1".into() } else { "0".into() },
    ));
    if let Some(root) = workspace_root {
        declared_env.push((
            "RAXOR_WORKSPACE_ROOT".into(),
            root.to_string_lossy().to_string(),
        ));
    }
    let mut read_write = vec![home_dir.to_path_buf()];
    let mut read_only: Vec<std::path::PathBuf> = Vec::new();
    if let Some(parent) = script_path.parent() {
        read_only.push(parent.to_path_buf());
    }
    if let Some(root) = workspace_root {
        match spec.permissions.workspace {
            WorkspacePermission::Write => read_write.push(root.to_path_buf()),
            WorkspacePermission::Read => read_only.push(root.to_path_buf()),
            WorkspacePermission::None => {}
        }
    }
    let mut prepared = crate::sandbox::SandboxExecutor::new(st.cfg.sandbox.clone())
        .prepare(&crate::sandbox::ExecutionRequest {
            kind: crate::sandbox::ExecutionKind::ScriptHandler,
            program: spec.language.interpreter().to_string(),
            args: vec![script_path.to_string_lossy().to_string()],
            cwd: cwd.to_path_buf(),
            env: declared_env,
            fs: crate::sandbox::FsAccess {
                read_write,
                read_only,
            },
            network_declared: spec.permissions.network,
            timeout_ms: Some(timeout_ms),
            max_output_bytes: Some(max_output as u64),
        })
        .map_err(|e| failure(e.code, e.message.clone(), false))?;
    let timeout_ms = prepared.effective_timeout_ms.unwrap_or(timeout_ms);
    let max_output = prepared
        .effective_max_output_bytes
        .map(|cap| cap as usize)
        .unwrap_or(max_output);
    let sandbox_summary = prepared.summary.clone();
    prepared
        .command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = prepared.command.spawn().map_err(|e| {
        failure(
            "script_error",
            format!(
                "failed to spawn {} for handler {}: {e}",
                spec.language.interpreter(),
                spec.handler_key
            ),
            false,
        )
    })?;
    if let Some(mut stdin) = child.stdin.take() {
        let bytes = envelope.to_string().into_bytes();
        tokio::spawn(async move {
            let _ = stdin.write_all(&bytes).await;
            let _ = stdin.shutdown().await;
        });
    }
    // Drain stdout/stderr retaining at most cap+1 bytes; overflow
    // flags the poll loop to kill the child promptly.
    let overflow = std::sync::Arc::new(AtomicBool::new(false));
    let spawn_reader = |pipe: Option<tokio::process::ChildStdout>| {
        let overflow = overflow.clone();
        tokio::spawn(async move {
            let mut retained: Vec<u8> = Vec::new();
            if let Some(mut pipe) = pipe {
                let mut buf = [0u8; 8192];
                loop {
                    match pipe.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if retained.len() <= max_output {
                                let take = (max_output + 1 - retained.len()).min(n);
                                retained.extend_from_slice(&buf[..take]);
                                if retained.len() > max_output {
                                    overflow.store(true, Ordering::SeqCst);
                                }
                            }
                        }
                    }
                }
            }
            retained
        })
    };
    let stdout_task = spawn_reader(child.stdout.take());
    let stderr_pipe = child.stderr.take();
    let overflow2 = overflow.clone();
    let stderr_task = tokio::spawn(async move {
        let mut retained: Vec<u8> = Vec::new();
        if let Some(mut pipe) = stderr_pipe {
            let mut buf = [0u8; 8192];
            loop {
                match pipe.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if retained.len() <= max_output {
                            let take = (max_output + 1 - retained.len()).min(n);
                            retained.extend_from_slice(&buf[..take]);
                            if retained.len() > max_output {
                                overflow2.store(true, Ordering::SeqCst);
                            }
                        }
                    }
                }
            }
        }
        retained
    });

    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => {
                return Err(failure("script_error", format!("wait failed: {e}"), false));
            }
        }
        if overflow.load(Ordering::SeqCst) {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(failure(
                "output_too_large",
                format!(
                    "script handler {} exceeded output cap of {max_output} bytes",
                    spec.handler_key
                ),
                false,
            ));
        }
        if Instant::now() >= deadline {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(failure(
                "script_timeout",
                format!(
                    "script handler {} timed out after {timeout_ms}ms",
                    spec.handler_key
                ),
                false,
            ));
        }
        if crate::workflows::is_cancel_requested(st, run_id).await {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(failure("cancelled", "workflow run cancelled", false));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    let stdout = stdout_task.await.unwrap_or_default();
    let stderr = stderr_task.await.unwrap_or_default();
    if stdout.len() > max_output || stderr.len() > max_output {
        return Err(failure(
            "output_too_large",
            format!(
                "script handler {} exceeded output cap of {max_output} bytes",
                spec.handler_key
            ),
            false,
        ));
    }
    if !status.success() {
        return Err(failure(
            "script_error",
            format!(
                "script handler {} exited with {}: {}",
                spec.handler_key,
                status
                    .code()
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "signal".into()),
                truncate(
                    &redact_secrets(&String::from_utf8_lossy(&stderr), &secret_values),
                    2000,
                )
            ),
            false,
        ));
    }
    let text = redact_secrets(&String::from_utf8_lossy(&stdout), &secret_values);
    let text = text.trim();
    if text.is_empty() {
        return Err(failure(
            "script_output_invalid",
            format!(
                "script handler {} produced no stdout JSON (stderr: {})",
                spec.handler_key,
                truncate(
                    &redact_secrets(&String::from_utf8_lossy(&stderr), &secret_values),
                    500,
                )
            ),
            false,
        ));
    }
    let output = serde_json::from_str::<Value>(text).map_err(|e| {
        failure(
            "script_output_invalid",
            format!(
                "script handler {} stdout is not a single JSON value: {e}",
                spec.handler_key
            ),
            false,
        )
    })?;
    Ok((output, sandbox_summary))
}

/// RSI R3 script adaptation commit+pin: the ONLY path that turns a
/// draft branch into a pinned handler, and only on the explicit
/// user action that calls it (confirm=true at the API layer).
/// Commits the draft worktree, merges the branch into the local
/// registry's main worktree, activates the new commit (entries
/// stored = pin available), and returns the handler pin. Never
/// pushes; a merge conflict aborts the merge and leaves the draft
/// intact for manual resolution.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn commit_draft_and_activate(
    st: &AppState,
    owner_id: &str,
    repo_id: &str,
    branch: &str,
    worktree_path: &str,
    handler_key: &str,
    message: &str,
) -> Result<Value, ApiError> {
    let repo = owned_repo(st, owner_id, repo_id).await?;
    if !is_local(&repo) {
        return Err(err(
            StatusCode::CONFLICT,
            "commit-pin is only supported for the local handler registry",
        ));
    }
    validate_branch(branch).map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    let worktree = PathBuf::from(worktree_path);
    if !worktree.join(".git").exists() {
        return Err(err(
            StatusCode::CONFLICT,
            "draft worktree is missing; re-create the adaptation draft",
        ));
    }
    ensure_git_identity(&worktree).await;
    git_ok(Some(&worktree), &["add", "-A"])
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let staged = git_ok(Some(&worktree), &["diff", "--cached", "--name-only"])
        .await
        .unwrap_or_default();
    if !staged.trim().is_empty() {
        git_ok(Some(&worktree), &["commit", "-m", message])
            .await
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    }
    let draft_head = git_ok(Some(&worktree), &["rev-parse", "HEAD"])
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let dir = require_clean(&repo).await?;
    ensure_git_identity(&dir).await;
    let main_head = git_ok(Some(&dir), &["rev-parse", "HEAD"])
        .await
        .unwrap_or_default();
    if main_head != draft_head {
        let merge = git(
            Some(&dir),
            &["merge", "--no-ff", "-m", message, branch],
            GIT_TIMEOUT,
        )
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        if !merge.success {
            let _ = git(Some(&dir), &["merge", "--abort"], GIT_SHORT_TIMEOUT).await;
            return Err(err(
                StatusCode::CONFLICT,
                format!(
                    "merging draft branch {branch} into the local registry \
                     conflicted; draft left intact for manual resolution: {}",
                    truncate(&merge.stderr, 500)
                ),
            ));
        }
    }
    let head = git_ok(Some(&dir), &["rev-parse", "HEAD"])
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let diff = activate_commit(st, &repo, &head).await.map_err(|errors| {
        err(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "committed {head} but handler validation failed: {}",
                errors.join("; ")
            ),
        )
    })?;
    let entry = fetch_one(
        &st.pool,
        "SELECT * FROM handler_entries WHERE repo_id = ? \
         AND commit_sha = ? AND handler_key = ?",
        &[json!(repo_id), json!(head), json!(handler_key)],
    )
    .await?;
    let pin = entry.as_ref().map(|e| {
        json!({
            "registry_id": repo_id,
            "handler_key": handler_key,
            "commit_sha": head,
            "source_hash": e["source_hash"],
            "version": entry_spec(e).map(|s| s.version),
        })
    });
    // Draft is merged; remove its worktree/branch so stale drafts
    // do not accumulate. Failure here does not unpin anything.
    let _ = git_ok(
        Some(&dir),
        &["worktree", "remove", "--force", worktree_path],
    )
    .await;
    let _ = git_ok(Some(&dir), &["branch", "-D", branch]).await;
    Ok(json!({
        "repo_id": repo_id,
        "handler_key": handler_key,
        "branch": branch,
        "commit": head,
        "draft_commit": draft_head,
        "committed": true,
        "pinned": pin.is_some(),
        "pin": pin,
        "diff": diff,
        "pushed": false,
    }))
}

#[cfg(test)]
mod sole_execution_tests {
    use super::*;

    fn spec(env: Vec<String>, secret_env: Vec<String>) -> ScriptHandlerSpec {
        serde_json::from_value(json!({
            "handler_key": "com.example.media.tts",
            "namespace": "com.example.media",
            "name": "tts",
            "path": "handlers/com.example/media/tts",
            "version": "1.0.0",
            "schema_version": 1,
            "language": "python",
            "entry": "main.py",
            "description": "",
            "effect_class": "external_non_idempotent",
            "mutating": true,
            "timeout_ms": 600000,
            "input_schema": {"type": "object"},
            "output_schema": {"type": "object"},
            "permissions": {
                "network": true,
                "workspace": "write",
                "env": env,
                "secret_env": secret_env,
            },
        }))
        .unwrap()
    }

    #[test]
    fn handler_env_allowlist_secret_refs_and_separation() {
        let lookup = |name: &str| match name {
            "MEDIA_BASE_URL" => Some("http://127.0.0.1:8787".into()),
            "RAXOR_PROXY_KEY" => Some("raxor-key-value".into()),
            "UNSLOTH_TOKEN" => Some("unsloth-secret-value".into()),
            "MY_FLAG" => Some("1".into()),
            _ => None,
        };
        let (env, secrets) = build_handler_env(
            &spec(
                vec!["MY_FLAG".into()],
                vec!["RAXOR_KEY=env:RAXOR_PROXY_KEY".into()],
            ),
            false,
            lookup,
        )
        .unwrap();
        assert!(env.contains(&("MEDIA_BASE_URL".into(), "http://127.0.0.1:8787".into())));
        assert!(env.contains(&("RAXOR_KEY".into(), "raxor-key-value".into())));
        assert!(!env.iter().any(|(_, v)| v == "unsloth-secret-value"));
        assert_eq!(
            redact_secrets("leaked raxor-key-value ok", &secrets),
            "leaked [redacted] ok"
        );
        // Declaring the upstream token is refused, naming only the var.
        let err = build_handler_env(&spec(vec![], vec!["UNSLOTH_TOKEN".into()]), false, lookup)
            .unwrap_err();
        assert!(err.contains("UNSLOTH_TOKEN"), "{err}");
        assert!(!err.contains("unsloth-secret-value"), "{err}");
        // Missing secret ref fails closed naming the server var.
        let err = build_handler_env(
            &spec(vec![], vec!["RAXOR_KEY=env:NOPE_KEY".into()]),
            false,
            lookup,
        )
        .unwrap_err();
        assert!(err.contains("NOPE_KEY"), "{err}");
        // Dry run: no server env at all.
        let (env, secrets) = build_handler_env(
            &spec(
                vec!["MY_FLAG".into()],
                vec!["RAXOR_KEY=env:RAXOR_PROXY_KEY".into()],
            ),
            true,
            lookup,
        )
        .unwrap();
        assert!(env.is_empty() && secrets.is_empty());
    }

    #[test]
    fn local_source_normalization_and_publish_gate() {
        assert_eq!(
            normalize_git_source("https://github.com/org/handlers.git"),
            "https://github.com/org/handlers.git"
        );
        let dir = std::env::temp_dir().join(format!("raxor-norm-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let canon = std::fs::canonicalize(&dir).unwrap();
        assert_eq!(
            normalize_git_source(&format!("file://{}", dir.display())),
            canon.to_string_lossy()
        );
        assert_eq!(
            normalize_git_source(&dir.to_string_lossy()),
            canon.to_string_lossy()
        );
        assert!(is_local_git_source(&format!("file://{}", dir.display())));
        assert!(!is_local_git_source("https://github.com/org/handlers.git"));
        assert_eq!(
            parse_handler_repos_env("/a/b, file:///c/d\nhttps://x/y.git"),
            vec!["/a/b", "/c/d", "https://x/y.git"]
        );
        assert!(auto_confirm_handlers_env(Some("1")));
        assert!(!auto_confirm_handlers_env(None));
        assert!(!auto_confirm_handlers_env(Some("0")));

        assert!(publish_disabled_no_gate(
            "com.example.publish.youtube",
            "publish_youtube",
            &json!({"publish": false})
        ));
        assert!(!publish_disabled_no_gate(
            "com.example.publish.youtube",
            "publish_youtube",
            &json!({"publish": true})
        ));
        assert!(!publish_disabled_no_gate(
            "com.example.media.tts",
            "tts",
            &json!({"publish": false})
        ));
    }
}
