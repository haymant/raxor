//! Wave B: dry-run sandbox for conversion proposals and template
//! revisions (docs/WORKFLOW-DRY-RUN.md).
//!
//! A dry run is a normal `workflow_runs` row with `mode='dry_run'`
//! driven by the existing worker (tokens, executions, events, chat
//! projection), plus one `workflow_dry_runs` record (migration
//! 0021) carrying the pinned input capture, the sandbox snapshot
//! description, the baseline manifest, and the assembled result.
//!
//! Safety model, enforced in `gate_transition` before any handler
//! dispatch:
//! - pure / local-idempotent handlers (builtins and script handlers
//!   without network) execute — but only inside an isolated sandbox
//!   snapshot of the bound workspace (git worktree at HEAD + dirty
//!   patch + untracked files, or a capped copy). The original
//!   workspace is never mutated; `workspace_root_for_run` resolves
//!   to the sandbox for dry runs.
//! - external-non-idempotent handlers, network-declaring script
//!   handlers, `builtin.copy_artifact` (a DB side effect), and
//!   subagent dispatch are mocked: the recorded output from the
//!   source chat when one was captured in the pinned input, else an
//!   explicit placeholder. Every mock carries
//!   `approval_needed: true` — a live run still needs the user's
//!   approval path for that effect.
//! - `raxor.agent_task` follows the recorded `agent_task_policy`:
//!   `mock` (default) never dispatches an agent; `readonly` runs
//!   only direct-LLM profiles with read/grep/glob tools against the
//!   sandbox and no MCP servers. ACP agent tasks are mocked even
//!   under `readonly`, because an external agent's tools cannot be
//!   constrained by this server.
//!
//! Honest limits: script handlers are not OS-sandboxed (same v1
//! limit as live runs — declared `network=false` is trusted, env
//! vars are stripped, cwd/HOME are the sandbox). A handler that
//! writes absolute paths outside the sandbox can still do so with
//! the server user's permissions; the diff only covers the sandbox
//! workspace subtree.
use crate::auth::AuthIdentity;
use crate::db::{fetch_all, fetch_one};
use crate::routes::{err, not_found, ApiError, ApiResult};
use crate::workflows::{
    append_event, begin_txn, commit, create_workflow_chat_projection, exec_conn, fetch_one_conn,
    gate, insert_revision, monotonic_nanos, owned_proposal, owned_run, owned_template, owner,
    process_epoch, rollback, spawn_workflow_worker, typed_errors, Claim,
};
use crate::AppState;
use axum::{
    extract::{Extension, Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    Json,
};
use raxor_core::{new_id, now_rfc3339};
use raxor_workflow::script_handler::WorkspacePermission;
use raxor_workflow::template::*;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path as FsPath, PathBuf};

pub const DRY_RUN_INPUT_SCHEMA: &str = "raxor.workflow-dry-run-input.v1";
const COMMAND_KIND: &str = "workflow_dry_run_create";
/// Copy/manifest caps: beyond these a snapshot fails visibly with
/// the reason instead of silently truncating the workspace.
pub const MAX_SNAPSHOT_FILES: usize = 20_000;
pub const MAX_SNAPSHOT_BYTES: u64 = 512 * 1024 * 1024;

/// Snapshot caps, overridable for sole/local execution
/// (`RAXOR_SNAPSHOT_MAX_FILES`, `RAXOR_SNAPSHOT_MAX_BYTES`);
/// values only ever tighten or loosen within sane bounds and
/// are recorded in the sandbox description.
#[derive(Clone, Copy, Debug)]
pub struct SnapshotCaps {
    pub max_files: usize,
    pub max_bytes: u64,
}
impl SnapshotCaps {
    pub fn from_env() -> Self {
        Self::from_lookup(|k| std::env::var(k).ok())
    }
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let files = lookup("RAXOR_SNAPSHOT_MAX_FILES")
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|n| *n > 0)
            .unwrap_or(MAX_SNAPSHOT_FILES)
            .min(200_000);
        let bytes = lookup("RAXOR_SNAPSHOT_MAX_BYTES")
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|n| *n > 0)
            .unwrap_or(MAX_SNAPSHOT_BYTES)
            .min(8 * 1024 * 1024 * 1024);
        Self {
            max_files: files,
            max_bytes: bytes,
        }
    }
}
impl Default for SnapshotCaps {
    fn default() -> Self {
        Self {
            max_files: MAX_SNAPSHOT_FILES,
            max_bytes: MAX_SNAPSHOT_BYTES,
        }
    }
}
const MAX_PATCH_BYTES: usize = 64 * 1024 * 1024;
const MAX_HASH_BYTES_TOTAL: u64 = 256 * 1024 * 1024;
const MAX_DIFF_LIST: usize = 500;
/// Retained sandboxes are swept after this many days (on the next
/// dry-run creation); the policy is recorded in the pinned input.
const RETAINED_SANDBOX_TTL_DAYS: i64 = 7;

#[derive(Debug, Clone)]
pub struct DryContext {
    pub dry_run_id: String,
    pub workflow_run_id: String,
    pub policy: String,
    pub pinned_input: Value,
    pub sandbox: Value,
    pub sandbox_root: PathBuf,
}

pub async fn context_for_run(st: &AppState, run_id: &str) -> Option<DryContext> {
    let row = fetch_one(
        &st.pool,
        "SELECT * FROM workflow_dry_runs WHERE workflow_run_id = ?",
        &[json!(run_id)],
    )
    .await
    .ok()
    .flatten()?;
    let sandbox = row["sandbox_json"].clone();
    let root = sandbox["workspace_root"].as_str().map(PathBuf::from)?;
    Some(DryContext {
        dry_run_id: row["id"].as_str().unwrap_or_default().to_string(),
        workflow_run_id: run_id.to_string(),
        policy: row["agent_task_policy"]
            .as_str()
            .unwrap_or("mock")
            .to_string(),
        pinned_input: row["pinned_input_json"].clone(),
        sandbox,
        sandbox_root: root,
    })
}

pub async fn is_dry_run(st: &AppState, run_id: &str) -> bool {
    fetch_one(
        &st.pool,
        "SELECT id FROM workflow_dry_runs WHERE workflow_run_id = ?",
        &[json!(run_id)],
    )
    .await
    .map(|r| r.is_some())
    .unwrap_or(false)
}

/// Profile revision pinned at dry-run capture time for one
/// transition (wins over "latest at claim time" in agent tasks).
pub async fn pinned_profile_revision(
    st: &AppState,
    run_id: &str,
    transition_key: &str,
) -> Option<i64> {
    let ctx = context_for_run(st, run_id).await?;
    ctx.pinned_input["profile_pins"]
        .as_array()?
        .iter()
        .find(|p| p["transition_key"].as_str() == Some(transition_key))
        .and_then(|p| p["profile_revision"].as_i64())
}

// ---------- side-effect classification + gating ----------

#[derive(Debug, Clone)]
struct TransitionClass {
    effect: EffectClass,
    mutating: bool,
    network: bool,
    workspace: WorkspacePermission,
    /// builtin | script | agent_task | subagent_dispatch | unknown
    kind: &'static str,
}

async fn classify(
    st: &AppState,
    owner_id: &str,
    transition: &TemplateTransition,
) -> TransitionClass {
    match transition.handler_key.as_str() {
        "raxor.agent_task" => TransitionClass {
            effect: EffectClass::ExternalNonIdempotent,
            mutating: true,
            network: true,
            workspace: WorkspacePermission::Write,
            kind: "agent_task",
        },
        "raxor.subagent_dispatch" => TransitionClass {
            effect: EffectClass::ExternalNonIdempotent,
            mutating: true,
            network: true,
            workspace: WorkspacePermission::Write,
            kind: "subagent_dispatch",
        },
        _ if transition.handler_pin.is_some() => {
            match crate::handler_registry::pinned_script_spec(st, owner_id, transition).await {
                Some(spec) => TransitionClass {
                    effect: spec.effect_class,
                    mutating: spec.mutating,
                    network: spec.permissions.network,
                    workspace: spec.permissions.workspace,
                    kind: "script",
                },
                // Pin not stored: execution would fail visibly in
                // the live path; classify conservatively so the
                // dry run mocks instead of guessing.
                None => TransitionClass {
                    effect: EffectClass::ExternalNonIdempotent,
                    mutating: true,
                    network: true,
                    workspace: WorkspacePermission::None,
                    kind: "script",
                },
            }
        }
        key => match lookup_handler(key, transition.handler_schema_version) {
            Some(spec) => TransitionClass {
                effect: spec.effect_class,
                mutating: matches!(key, "builtin.copy_artifact"),
                network: false,
                workspace: if matches!(key, "builtin.latest_file" | "builtin.read_first_line") {
                    WorkspacePermission::Read
                } else {
                    WorkspacePermission::None
                },
                kind: "builtin",
            },
            None => TransitionClass {
                effect: EffectClass::ExternalNonIdempotent,
                mutating: true,
                network: true,
                workspace: WorkspacePermission::None,
                kind: "unknown",
            },
        },
    }
}

fn effect_str(effect: EffectClass) -> &'static str {
    match effect {
        EffectClass::Pure => "pure",
        EffectClass::LocalIdempotent => "local_idempotent",
        EffectClass::ExternalNonIdempotent => "external_non_idempotent",
    }
}

pub enum Gate {
    Execute { anchor: Value },
    Mock { output: Value, anchor: Value },
}

fn mock_output(
    ctx: &DryContext,
    transition: &TemplateTransition,
    class: &TransitionClass,
    reason: &str,
) -> Gate {
    let recorded = ctx
        .pinned_input
        .get("recorded_outputs")
        .and_then(|r| r.get(&transition.key))
        .cloned();
    let (mut output, recorded_flag, source) = match &recorded {
        Some(entry) => {
            let raw = entry.get("output").cloned().unwrap_or(Value::Null);
            let output = if raw.is_object() {
                raw
            } else if let Some(text) = raw.as_str() {
                json!({ "text": text, "recorded_result": raw })
            } else {
                json!({ "value": raw, "recorded_result": raw })
            };
            (output, true, entry.get("source").cloned())
        }
        None => (
            json!({
                "text": format!(
                    "[dry-run mock] transition {} ({}) was not executed: {}. \
                     Approval is needed before a live run performs this effect.",
                    transition.key, transition.handler_key, reason
                ),
                "mocked": true,
            }),
            false,
            None,
        ),
    };
    let anchor = json!({
        "mocked": true,
        "recorded": recorded_flag,
        "recorded_source": source,
        "approval_needed": true,
        "effect_class": effect_str(class.effect),
        "handler_kind": class.kind,
        "agent_task_policy": ctx.policy,
        "reason": reason,
        "executed_in_sandbox": false,
    });
    if let Some(obj) = output.as_object_mut() {
        obj.insert("_dry_run".into(), anchor.clone());
    }
    Gate::Mock { output, anchor }
}

/// Dry-run gate consulted by `execute_handler` before dispatch.
/// `None` = live run (no gating). Mocked transitions never reach a
/// handler, an agent, an MCP server, or an external system.
pub(crate) async fn gate_transition(
    st: &AppState,
    run_id: &str,
    claim: &Claim,
) -> Option<Result<Gate, HandlerFailure>> {
    let ctx = context_for_run(st, run_id).await?;
    let transition = &claim.transition;
    let owner_id = fetch_one(
        &st.pool,
        "SELECT owner_id FROM workflow_runs WHERE id = ?",
        &[json!(run_id)],
    )
    .await
    .ok()
    .flatten()
    .and_then(|r| r["owner_id"].as_str().map(str::to_string))
    .unwrap_or_default();
    let class = classify(st, &owner_id, transition).await;
    let execute_anchor = |reason: &str| {
        json!({
            "mocked": false,
            "recorded": false,
            "approval_needed": false,
            "effect_class": effect_str(class.effect),
            "handler_kind": class.kind,
            "agent_task_policy": ctx.policy,
            "reason": reason,
            "executed_in_sandbox": true,
        })
    };
    let gate = match class.kind {
        "agent_task" => {
            if ctx.policy != "readonly" {
                mock_output(
                    &ctx,
                    transition,
                    &class,
                    "agent_task_policy=mock: no agent was dispatched",
                )
            } else {
                // Readonly runs only direct-LLM profiles (tool loop
                // constrained in execute_llm_agent_task). ACP agents
                // are external processes whose tools this server
                // cannot constrain, so they stay mocked.
                let args = parse_agent_args(&transition.args).ok();
                let profile_id = args
                    .as_ref()
                    .map(|a| a.profile_id.clone())
                    .unwrap_or_else(|| "default".into());
                let revision = pinned_profile_revision(st, run_id, &transition.key).await;
                let profile = match revision {
                    Some(rev) => {
                        fetch_one(
                            &st.pool,
                            "SELECT executor_kind FROM profiles WHERE id = ? AND revision = ?",
                            &[json!(profile_id), json!(rev)],
                        )
                        .await
                    }
                    None => {
                        fetch_one(
                            &st.pool,
                            "SELECT executor_kind FROM profiles WHERE id = ? \
                             ORDER BY revision DESC LIMIT 1",
                            &[json!(profile_id)],
                        )
                        .await
                    }
                }
                .ok()
                .flatten();
                match profile.as_ref().and_then(|p| p["executor_kind"].as_str()) {
                    Some("llm") => Gate::Execute {
                        anchor: execute_anchor(
                            "agent_task_policy=readonly: direct LLM with \
                             read/grep/glob tools only, no MCP, sandbox root",
                        ),
                    },
                    _ => mock_output(
                        &ctx,
                        transition,
                        &class,
                        "agent_task_policy=readonly but the pinned profile is not a \
                         direct-LLM profile; an ACP agent's tools cannot be \
                         constrained to readonly, so it was mocked",
                    ),
                }
            }
        }
        "subagent_dispatch" => mock_output(
            &ctx,
            transition,
            &class,
            "subagent dispatch spawns external agent children; mocked in dry run",
        ),
        _ if transition.handler_key == "raxor.hitl_handoff" => mock_output(
            &ctx,
            transition,
            &class,
            "raxor.hitl_handoff parks waiting for a human/external-agent              result; mocked in dry run (no handoff created)",
        ),
        _ if transition.handler_key == "builtin.copy_artifact" => mock_output(
            &ctx,
            transition,
            &class,
            "builtin.copy_artifact writes an artifact row outside the sandbox; mocked",
        ),
        _ if class.effect == EffectClass::ExternalNonIdempotent => mock_output(
            &ctx,
            transition,
            &class,
            "external non-idempotent effect; never executed in a dry run",
        ),
        _ if class.network => mock_output(
            &ctx,
            transition,
            &class,
            "handler declares network permission; never executed in a dry run",
        ),
        _ => Gate::Execute {
            anchor: execute_anchor(
                "pure/local-idempotent handler executed inside the sandbox snapshot",
            ),
        },
    };
    Some(Ok(gate))
}

// ---------- sandbox snapshot (blocking filesystem/git work) ----------

struct PreparedSandbox {
    sandbox_json: Value,
    baseline_manifest: Value,
}

fn git_output(dir: &FsPath, args: &[&str]) -> Result<(bool, Vec<u8>, String), String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .map_err(|e| format!("failed to run git {}: {e}", args.join(" ")))?;
    Ok((
        out.status.success(),
        out.stdout,
        String::from_utf8_lossy(&out.stderr).trim().to_string(),
    ))
}

fn git_text(dir: &FsPath, args: &[&str]) -> Option<String> {
    let (ok, stdout, _) = git_output(dir, args).ok()?;
    if !ok {
        return None;
    }
    let text = String::from_utf8_lossy(&stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

fn rel_slash(root: &FsPath, path: &FsPath) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join("/")
}

fn mtime_ms(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .map(|t| match t.duration_since(std::time::UNIX_EPOCH) {
            Ok(d) => d.as_millis() as i64,
            Err(e) => -(e.duration().as_millis() as i64),
        })
        .unwrap_or(0)
}

/// Restore a file's mtime from the original so mtime-sensitive
/// handlers (builtin.latest_file) see the same ordering in the
/// sandbox as in the bound workspace.
#[cfg(unix)]
fn restore_mtime(from: &FsPath, to: &FsPath) {
    if let Ok(meta) = std::fs::metadata(from) {
        if let Ok(modified) = meta.modified() {
            if let Ok(dur) = modified.duration_since(std::time::UNIX_EPOCH) {
                let times = [
                    libc::timespec {
                        tv_sec: dur.as_secs() as libc::time_t,
                        tv_nsec: dur.subsec_nanos() as libc::c_long,
                    },
                    libc::timespec {
                        tv_sec: dur.as_secs() as libc::time_t,
                        tv_nsec: dur.subsec_nanos() as libc::c_long,
                    },
                ];
                if let Ok(cpath) = std::ffi::CString::new(to.as_os_str().as_encoded_bytes()) {
                    unsafe {
                        libc::utimensat(libc::AT_FDCWD, cpath.as_ptr(), times.as_ptr(), 0);
                    }
                }
            }
        }
    }
}
#[cfg(not(unix))]
fn restore_mtime(_from: &FsPath, _to: &FsPath) {}

struct CopyStats {
    files: usize,
    bytes: u64,
    caps: SnapshotCaps,
    skipped_symlinks: Vec<String>,
    excluded_git_dirs: usize,
}

/// Copy one file/dir tree into the sandbox with caps. Symlinks are
/// recreated only when their target stays inside the source root
/// (an external symlink would let a sandbox write reach the
/// original); external symlinks are skipped and recorded.
fn copy_tree(
    src_root: &FsPath,
    src: &FsPath,
    dst: &FsPath,
    stats: &mut CopyStats,
) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(src)
        .map_err(|e| format!("cannot stat {}: {e}", src.display()))?;
    let ft = meta.file_type();
    if ft.is_symlink() {
        let target = std::fs::read_link(src)
            .map_err(|e| format!("cannot read symlink {}: {e}", src.display()))?;
        let resolved = if target.is_absolute() {
            target.clone()
        } else {
            src.parent().unwrap_or(src_root).join(&target)
        };
        let inside = std::fs::canonicalize(&resolved)
            .map(|c| c.starts_with(src_root))
            .unwrap_or(false);
        if !inside {
            stats.skipped_symlinks.push(rel_slash(src_root, src));
            return Ok(());
        }
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, dst)
            .map_err(|e| format!("cannot recreate symlink {}: {e}", dst.display()))?;
        #[cfg(not(unix))]
        {
            // No symlink recreation: copy the target content.
            let canon = std::fs::canonicalize(&resolved).map_err(|e| e.to_string())?;
            return copy_tree(src_root, &canon, dst, stats);
        }
        return Ok(());
    }
    if ft.is_dir() {
        if src.file_name().map(|n| n == ".git").unwrap_or(false) && src != src_root {
            stats.excluded_git_dirs += 1;
            return Ok(());
        }
        std::fs::create_dir_all(dst).map_err(|e| e.to_string())?;
        let mut entries: Vec<_> = std::fs::read_dir(src)
            .map_err(|e| format!("cannot read {}: {e}", src.display()))?
            .filter_map(|e| e.ok())
            .collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            copy_tree(src_root, &entry.path(), &dst.join(entry.file_name()), stats)?;
        }
        return Ok(());
    }
    if ft.is_file() {
        stats.files += 1;
        stats.bytes += meta.len();
        if stats.files > stats.caps.max_files {
            return Err(format!(
                "workspace snapshot exceeds {} files; \
                 bind a smaller workspace or a subdirectory worktree",
                stats.caps.max_files
            ));
        }
        if stats.bytes > stats.caps.max_bytes {
            return Err(format!(
                "workspace snapshot exceeds {} bytes; bind a smaller workspace",
                stats.caps.max_bytes
            ));
        }
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::copy(src, dst).map_err(|e| format!("cannot copy {}: {e}", src.display()))?;
        restore_mtime(src, dst);
        return Ok(());
    }
    // FIFOs/sockets/devices are not copied; recorded as skipped.
    stats
        .skipped_symlinks
        .push(format!("{} (special file)", rel_slash(src_root, src)));
    Ok(())
}

/// Baseline/current manifest of the sandbox workspace subtree.
/// Hashing is capped; entries past the cap record size+mtime only
/// and the manifest is flagged truncated (diff then compares
/// size+mtime for those paths, never silently claiming equality).
fn manifest(root: &FsPath) -> Value {
    let mut entries = BTreeMap::new();
    let mut hashed: u64 = 0;
    let mut truncated = false;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut items: Vec<_> = read.filter_map(|e| e.ok()).collect();
        items.sort_by_key(|e| e.file_name());
        for entry in items {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            let rel = rel_slash(root, &path);
            if meta.file_type().is_dir() {
                if entry.file_name() == ".git" {
                    continue;
                }
                stack.push(path);
            } else if meta.file_type().is_symlink() {
                let target = std::fs::read_link(&path)
                    .map(|t| t.to_string_lossy().to_string())
                    .unwrap_or_default();
                entries.insert(
                    rel,
                    json!({"kind": "symlink", "target": target,
                           "size": meta.len(), "mtime_ms": mtime_ms(&meta)}),
                );
            } else if meta.is_file() {
                if entries.len() >= MAX_SNAPSHOT_FILES {
                    truncated = true;
                    continue;
                }
                let hash = if hashed + meta.len() <= MAX_HASH_BYTES_TOTAL {
                    hashed += meta.len();
                    std::fs::read(&path).ok().map(|bytes| {
                        let mut h = Sha256::new();
                        h.update(&bytes);
                        hex::encode(h.finalize())
                    })
                } else {
                    truncated = true;
                    None
                };
                entries.insert(
                    rel,
                    json!({"kind": "file", "size": meta.len(),
                           "sha256": hash, "mtime_ms": mtime_ms(&meta)}),
                );
            }
        }
    }
    let total_bytes: u64 = entries.values().filter_map(|e| e["size"].as_u64()).sum();
    json!({
        "entries": entries,
        "file_count": entries.len(),
        "total_bytes": total_bytes,
        "truncated": truncated,
    })
}

fn diff_manifests(baseline: &Value, current: &Value) -> Value {
    let base = baseline["entries"].as_object().cloned().unwrap_or_default();
    let cur = current["entries"].as_object().cloned().unwrap_or_default();
    let mut added = Vec::new();
    let mut modified = Vec::new();
    let mut deleted = Vec::new();
    for (path, entry) in &cur {
        match base.get(path) {
            None => added.push(json!({"path": path, "size": entry["size"]})),
            Some(old) => {
                let changed = old["kind"] != entry["kind"]
                    || old["size"] != entry["size"]
                    || old["target"] != entry["target"]
                    || match (old["sha256"].as_str(), entry["sha256"].as_str()) {
                        (Some(a), Some(b)) => a != b,
                        _ => old["mtime_ms"] != entry["mtime_ms"],
                    };
                if changed {
                    modified.push(json!({
                        "path": path,
                        "before_size": old["size"], "after_size": entry["size"],
                        "before_sha256": old["sha256"], "after_sha256": entry["sha256"],
                    }));
                }
            }
        }
    }
    for (path, entry) in &base {
        if !cur.contains_key(path) {
            deleted.push(json!({"path": path, "size": entry["size"]}));
        }
    }
    let counts = json!({
        "added": added.len(), "modified": modified.len(), "deleted": deleted.len(),
    });
    let truncated = added.len() > MAX_DIFF_LIST
        || modified.len() > MAX_DIFF_LIST
        || deleted.len() > MAX_DIFF_LIST
        || baseline["truncated"] == json!(true)
        || current["truncated"] == json!(true);
    added.truncate(MAX_DIFF_LIST);
    modified.truncate(MAX_DIFF_LIST);
    deleted.truncate(MAX_DIFF_LIST);
    json!({
        "scope": "sandbox workspace subtree (original workspace untouched)",
        "counts": counts,
        "added": added, "modified": modified, "deleted": deleted,
        "baseline_file_count": baseline["file_count"],
        "current_file_count": current["file_count"],
        "baseline_total_bytes": baseline["total_bytes"],
        "current_total_bytes": current["total_bytes"],
        "truncated": truncated,
    })
}

/// Prepare the isolated sandbox. Git workspaces get a detached
/// worktree at HEAD with the dirty patch applied and untracked
/// files copied in; non-git workspaces get a capped copy; no
/// workspace gets an empty directory. The original is only read.
fn prepare_sandbox(
    lake_dir: &FsPath,
    dry_run_id: &str,
    original_root: Option<&FsPath>,
    retain: bool,
) -> Result<PreparedSandbox, String> {
    prepare_sandbox_with_caps(
        lake_dir,
        dry_run_id,
        original_root,
        retain,
        SnapshotCaps::from_env(),
    )
}

fn prepare_sandbox_with_caps(
    lake_dir: &FsPath,
    dry_run_id: &str,
    original_root: Option<&FsPath>,
    retain: bool,
    caps: SnapshotCaps,
) -> Result<PreparedSandbox, String> {
    let base = lake_dir.join("dry-runs").join(dry_run_id);
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).map_err(|e| format!("cannot create sandbox dir: {e}"))?;
    let cleanup_policy = if retain {
        format!(
            "retained after the run (DELETE /workflow-dry-runs/{{id}}/sandbox \
             removes it; retained sandboxes are swept after {RETAINED_SANDBOX_TTL_DAYS} days)"
        )
    } else {
        "removed after the post-run diff is captured".to_string()
    };
    let finish = |mut sandbox: Value, workspace_root: PathBuf| -> Result<PreparedSandbox, String> {
        sandbox["workspace_root"] = json!(workspace_root.to_string_lossy());
        sandbox["sandbox_dir"] = json!(base.to_string_lossy());
        sandbox["cleanup_policy"] = json!(cleanup_policy);
        sandbox["retained"] = json!(retain);
        sandbox["caps"] = json!({
            "max_files": caps.max_files,
            "max_bytes": caps.max_bytes,
        });
        let baseline = manifest(&workspace_root);
        sandbox["baseline_file_count"] = baseline["file_count"].clone();
        sandbox["baseline_total_bytes"] = baseline["total_bytes"].clone();
        sandbox["baseline_truncated"] = baseline["truncated"].clone();
        Ok(PreparedSandbox {
            sandbox_json: sandbox,
            baseline_manifest: baseline,
        })
    };
    let Some(root) = original_root else {
        let workspace = base.join("workspace");
        std::fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;
        return finish(
            json!({"kind": "empty", "original_root": Value::Null,
                   "git": {"is_repo": false},
                   "note": "no workspace bound; pure/mocked transitions only"}),
            workspace,
        );
    };
    let root = std::fs::canonicalize(root)
        .map_err(|e| format!("bound workspace {} is not accessible: {e}", root.display()))?;
    // Git path: detached worktree at HEAD + dirty state.
    if let Some(toplevel) = git_text(&root, &["rev-parse", "--show-toplevel"])
        .and_then(|t| std::fs::canonicalize(t).ok())
    {
        if root.starts_with(&toplevel) {
            if let Some(head) = git_text(&toplevel, &["rev-parse", "HEAD"]) {
                return prepare_git_sandbox(&base, &root, &toplevel, &head, caps, finish);
            }
            // Unborn HEAD: fall through to a copy, recorded below.
        }
    }
    let workspace = base.join("workspace");
    let mut stats = CopyStats {
        files: 0,
        bytes: 0,
        caps,
        skipped_symlinks: Vec::new(),
        excluded_git_dirs: 0,
    };
    // Copy children (not the root itself) so a root .git is excluded.
    std::fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;
    let mut entries: Vec<_> = std::fs::read_dir(&root)
        .map_err(|e| format!("cannot read workspace {}: {e}", root.display()))?
        .filter_map(|e| e.ok())
        .collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        if entry.file_name() == ".git" {
            stats.excluded_git_dirs += 1;
            continue;
        }
        copy_tree(
            &root,
            &entry.path(),
            &workspace.join(entry.file_name()),
            &mut stats,
        )?;
    }
    finish(
        json!({
            "kind": "copy",
            "original_root": root.to_string_lossy(),
            "git": {"is_repo": false},
            "copied_files": stats.files,
            "copied_bytes": stats.bytes,
            "skipped_symlinks": stats.skipped_symlinks,
            "excluded_git_dirs": stats.excluded_git_dirs,
            "note": "non-git workspace copied with caps; .git excluded; \
                     external symlinks skipped (recorded), never followed",
        }),
        workspace,
    )
}

fn prepare_git_sandbox(
    base: &FsPath,
    root: &FsPath,
    toplevel: &FsPath,
    head: &str,
    caps: SnapshotCaps,
    finish: impl FnOnce(Value, PathBuf) -> Result<PreparedSandbox, String>,
) -> Result<PreparedSandbox, String> {
    // Size cap preflight for the tracked tree (the copy path
    // caps as it copies; a git worktree would otherwise
    // materialise an unbounded checkout before any check).
    let rel_root_pre = root.strip_prefix(toplevel).unwrap_or(FsPath::new(""));
    let mut ls_args: Vec<String> =
        vec!["ls-tree".into(), "-r".into(), "-l".into(), head.to_string()];
    if !rel_root_pre.as_os_str().is_empty() {
        ls_args.push("--".into());
        ls_args.push(rel_root_pre.to_string_lossy().to_string());
    }
    let ls_refs: Vec<&str> = ls_args.iter().map(|a| a.as_str()).collect();
    let (_, ls_bytes, _) = git_output(toplevel, &ls_refs)?;
    let (mut tracked_files, mut tracked_bytes) = (0usize, 0u64);
    for line in String::from_utf8_lossy(&ls_bytes).lines() {
        // "<mode> <type> <sha> <size>\t<path>" (size '-' for trees)
        if let Some(meta) = line.split('\t').next() {
            if let Some(size) = meta.split_whitespace().nth(3) {
                if let Ok(n) = size.parse::<u64>() {
                    tracked_files += 1;
                    tracked_bytes = tracked_bytes.saturating_add(n);
                }
            }
        }
    }
    if tracked_files > caps.max_files || tracked_bytes > caps.max_bytes {
        return Err(format!(
            "workspace snapshot exceeds caps ({tracked_files} tracked files / \
             {tracked_bytes} bytes; caps {} files / {} bytes); \
             bind a smaller workspace or a subdirectory worktree",
            caps.max_files, caps.max_bytes
        ));
    }
    let branch = git_text(toplevel, &["branch", "--show-current"]);
    let (_, status_bytes, _) = git_output(
        toplevel,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )?;
    let status_text = String::from_utf8_lossy(&status_bytes).to_string();
    let mut dirty_entries: Vec<String> = Vec::new();
    let mut untracked: Vec<String> = Vec::new();
    for entry in status_text.split('\0').filter(|e| e.len() > 3) {
        let (code, path) = entry.split_at(3.min(entry.len()));
        dirty_entries.push(entry.to_string());
        if code.starts_with("??") {
            untracked.push(path.to_string());
        }
    }
    let dirty = !dirty_entries.is_empty();
    let (_, patch, _) = git_output(toplevel, &["diff", "HEAD", "--binary"])?;
    if patch.len() > MAX_PATCH_BYTES {
        return Err(format!(
            "dirty patch is {} bytes (cap {MAX_PATCH_BYTES}); commit or stash \
             part of the workspace before a dry run",
            patch.len()
        ));
    }
    let patch_hash = {
        let mut h = Sha256::new();
        h.update(&patch);
        hex::encode(h.finalize())
    };
    let repo = base.join("repo");
    let (ok, _, stderr) = git_output(
        toplevel,
        &["worktree", "add", "--detach", &repo.to_string_lossy(), head],
    )?;
    if !ok {
        return Err(format!(
            "git worktree add failed for {}: {stderr}",
            toplevel.display()
        ));
    }
    let cleanup_on_err = |repo: &FsPath| {
        let _ = git_output(
            toplevel,
            &["worktree", "remove", "--force", &repo.to_string_lossy()],
        );
        let _ = std::fs::remove_dir_all(base);
    };
    // Apply staged+unstaged dirty changes inside the sandbox only.
    if !patch.is_empty() {
        use std::io::Write;
        let mut child = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["apply", "--whitespace=nowarn", "-"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot run git apply: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(&patch);
        }
        let out = child
            .wait_with_output()
            .map_err(|e| format!("git apply failed: {e}"))?;
        if !out.status.success() {
            cleanup_on_err(&repo);
            return Err(format!(
                "dirty patch did not apply cleanly in the sandbox worktree: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
    }
    // Untracked files (ignored files are not copied; recorded).
    // Untracked copies count against the same caps as the
    // tracked tree, so the combined snapshot stays bounded.
    let mut stats = CopyStats {
        files: tracked_files,
        bytes: tracked_bytes,
        caps,
        skipped_symlinks: Vec::new(),
        excluded_git_dirs: 0,
    };
    for rel in &untracked {
        let src = toplevel.join(rel);
        let dst = repo.join(rel);
        if let Err(e) = copy_tree(toplevel, &src, &dst, &mut stats) {
            cleanup_on_err(&repo);
            return Err(e);
        }
    }
    // Restore mtimes across the workspace subtree so latest-file
    // ordering matches the original.
    restore_mtimes(
        root,
        &repo.join(root.strip_prefix(toplevel).unwrap_or(FsPath::new(""))),
    );
    let rel_root = root.strip_prefix(toplevel).unwrap_or(FsPath::new(""));
    let workspace_root = repo.join(rel_root);
    if !workspace_root.is_dir() {
        cleanup_on_err(&repo);
        return Err(format!(
            "workspace subdirectory {} does not exist at HEAD {head} in the sandbox",
            rel_root.display()
        ));
    }
    finish(
        json!({
            "kind": "git_worktree",
            "original_root": root.to_string_lossy(),
            "repo_path": repo.to_string_lossy(),
            "git": {
                "is_repo": true,
                "toplevel": toplevel.to_string_lossy(),
                "head": head,
                "branch": branch,
                "dirty": dirty,
                "status_porcelain": dirty_entries,
                "dirty_patch_hash": patch_hash,
                "dirty_patch_bytes": patch.len(),
                "untracked_files": untracked,
                "ignored_files_copied": false,
            },
            "skipped_symlinks": stats.skipped_symlinks,
            "note": "detached git worktree at HEAD; dirty patch applied and \
                     untracked files copied inside the sandbox only; ignored \
                     files are not copied",
        }),
        workspace_root,
    )
}

fn restore_mtimes(src_root: &FsPath, dst_root: &FsPath) {
    let mut stack = vec![src_root.to_path_buf()];
    let mut seen = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in read.filter_map(|e| e.ok()) {
            seen += 1;
            if seen > MAX_SNAPSHOT_FILES {
                return;
            }
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_dir() {
                if entry.file_name() != ".git" {
                    stack.push(path);
                }
            } else if meta.is_file() {
                let rel = path.strip_prefix(src_root).unwrap_or(&path);
                let dst = dst_root.join(rel);
                if dst.is_file() {
                    restore_mtime(&path, &dst);
                }
            }
        }
    }
}

/// Remove a sandbox (git worktree deregistration + directory).
/// Best-effort and idempotent; the original workspace is never
/// touched (only `git worktree remove` metadata in its .git).
fn cleanup_sandbox(sandbox: &Value) {
    if sandbox["kind"].as_str() == Some("git_worktree") {
        if let (Some(toplevel), Some(repo)) = (
            sandbox["git"]["toplevel"].as_str(),
            sandbox["repo_path"].as_str(),
        ) {
            let _ = git_output(
                FsPath::new(toplevel),
                &["worktree", "remove", "--force", repo],
            );
            let _ = git_output(FsPath::new(toplevel), &["worktree", "prune"]);
        }
    }
    if let Some(dir) = sandbox["sandbox_dir"].as_str() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

// ---------- creation ----------

fn unprocessable(message: impl Into<String>) -> ApiError {
    err(StatusCode::UNPROCESSABLE_ENTITY, message)
}

async fn sweep_retained_sandboxes(st: &AppState) {
    let cutoff = {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
            - RETAINED_SANDBOX_TTL_DAYS * 86_400;
        raxor_core::rfc3339_from_unix(secs.max(0))
    };
    let rows = fetch_all(
        &st.pool,
        "SELECT * FROM workflow_dry_runs WHERE retain_sandbox = 1 \
         AND sandbox_cleaned_at IS NULL AND completed_at IS NOT NULL \
         AND completed_at < ? LIMIT 50",
        &[json!(cutoff)],
    )
    .await
    .unwrap_or_default();
    for row in rows {
        let sandbox = row["sandbox_json"].clone();
        let _ = tokio::task::spawn_blocking(move || cleanup_sandbox(&sandbox)).await;
        let _ = crate::db::execute(
            &st.pool,
            "UPDATE workflow_dry_runs SET sandbox_cleaned_at = ? WHERE id = ?",
            &[json!(now_rfc3339()), row["id"].clone()],
        )
        .await;
    }
}

/// Recorded outputs captured from the proposal's source chat: for
/// each transition classification, the first source tool-call part
/// with a recorded result. Deterministic; ids + hashes in the
/// pinned input make the capture auditable (Wave C compares
/// against exactly this).
async fn recorded_outputs_from_proposal(st: &AppState, proposal: &Value) -> Value {
    let mut out = Map::new();
    let message_ids: Vec<String> = proposal["source_scope_json"]["message_ids"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if message_ids.is_empty() {
        return Value::Object(out);
    }
    let mut messages: HashMap<String, Value> = HashMap::new();
    for id in &message_ids {
        if let Ok(Some(row)) = fetch_one(
            &st.pool,
            "SELECT * FROM messages WHERE id = ?",
            &[json!(id)],
        )
        .await
        {
            messages.insert(id.clone(), row);
        }
    }
    let classifications = proposal["classifications_json"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    for class in &classifications {
        let Some(key) = class["transition_key"].as_str() else {
            continue;
        };
        for source_ref in class["source_refs"].as_array().cloned().unwrap_or_default() {
            let (Some(mid), Some(idx)) = (
                source_ref["message_id"].as_str(),
                source_ref["part_index"].as_u64(),
            ) else {
                continue;
            };
            let Some(part) = messages
                .get(mid)
                .and_then(|m| m["parts_json"].as_array().cloned())
                .and_then(|parts| parts.get(idx as usize).cloned())
            else {
                continue;
            };
            if part["type"].as_str() != Some("tool-call") || part.get("result").is_none() {
                continue;
            }
            let result = part["result"].clone();
            let text = match &result {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            out.insert(
                key.to_string(),
                json!({
                    "output": {
                        "text": text,
                        "recorded_result": result,
                        "tool_name": part["toolName"],
                        "tool_call_id": part["toolCallId"],
                    },
                    "source": {
                        "kind": "source_chat_tool_call",
                        "message_id": mid,
                        "part_index": idx,
                        "tool_call_id": part["toolCallId"],
                        "tool_name": part["toolName"],
                    },
                }),
            );
            break;
        }
    }
    Value::Object(out)
}

fn normalize_recorded_outputs(raw: Option<&Value>) -> Result<Map<String, Value>, ApiError> {
    let mut out = Map::new();
    let Some(raw) = raw.filter(|v| !v.is_null()) else {
        return Ok(out);
    };
    let obj = raw.as_object().ok_or_else(|| {
        err(
            StatusCode::BAD_REQUEST,
            "recorded_outputs must be an object keyed by transition key",
        )
    })?;
    for (key, value) in obj {
        if value.is_object() && value.get("output").is_some() {
            out.insert(key.clone(), value.clone());
        } else {
            out.insert(
                key.clone(),
                json!({"output": value, "source": {"kind": "request"}}),
            );
        }
    }
    Ok(out)
}

struct DrySource {
    kind: &'static str,
    proposal: Option<Value>,
    template_id: String,
    revision: Value,
    definition: TemplateDefinition,
    conversation_id: String,
}

/// Materialize a validated proposal definition as an archived
/// draft revision so the existing engine can drive it. The hidden
/// template is archived (never listed as a runnable template) and
/// the revision stays draft — a dry run never publishes anything.
/// Reused across dry runs of the same proposal definition.
async fn materialize_proposal_revision(
    st: &AppState,
    owner_id: &str,
    proposal: &Value,
    definition: &TemplateDefinition,
) -> Result<(String, Value), ApiError> {
    let definition_hash = template_content_hash(definition);
    if let Ok(Some(existing)) = fetch_one(
        &st.pool,
        "SELECT workflow_template_id, workflow_template_revision_id \
         FROM workflow_dry_runs WHERE proposal_id = ? AND definition_hash = ? \
         AND workflow_template_revision_id IS NOT NULL ORDER BY created_at DESC LIMIT 1",
        &[proposal["id"].clone(), json!(definition_hash)],
    )
    .await
    {
        if let (Some(tid), Some(rid)) = (
            existing["workflow_template_id"].as_str(),
            existing["workflow_template_revision_id"].as_str(),
        ) {
            if let Ok(Some(revision)) = fetch_one(
                &st.pool,
                "SELECT * FROM workflow_template_revisions WHERE id = ?",
                &[json!(rid)],
            )
            .await
            {
                return Ok((tid.to_string(), revision));
            }
        }
    }
    let template_id = new_id();
    let now = now_rfc3339();
    crate::db::execute(
        &st.pool,
        "INSERT INTO workflow_templates (id, owner_id, name, description, \
         created_at, updated_at, archived_at) VALUES (?,?,?,?,?,?,?)",
        &[
            json!(template_id),
            json!(owner_id),
            json!(format!(
                "Dry run · {}",
                proposal["name"].as_str().unwrap_or("proposal")
            )),
            json!(format!(
                "Archived dry-run materialization of proposal {} — not a \
                 published template; publishing still requires explicit publish.",
                proposal["id"].as_str().unwrap_or("")
            )),
            json!(now.clone()),
            json!(now.clone()),
            json!(now),
        ],
    )
    .await?;
    let provenance = json!({
        "source": "dry_run_proposal",
        "proposal_id": proposal["id"],
        "proposal_definition_hash": proposal["definition_hash"],
        "source_hash": proposal["source_hash"],
    });
    let revision =
        insert_revision(st, &template_id, owner_id, definition, false, &provenance).await?;
    Ok((template_id, revision))
}

async fn resolve_source(
    st: &AppState,
    owner_id: &str,
    body: &Value,
) -> Result<DrySource, ApiError> {
    if let Some(proposal_id) = body["proposal_id"].as_str().filter(|s| !s.is_empty()) {
        let proposal = owned_proposal(st, owner_id, proposal_id).await?;
        if proposal["status"].as_str() == Some("rejected") || proposal["definition_json"].is_null()
        {
            return Err(unprocessable(format!(
                "proposal is {} and has no validated definition to dry-run: {}",
                proposal["status"].as_str().unwrap_or("unknown"),
                proposal["validation_errors_json"]
            )));
        }
        let conversation_id = proposal["conversation_id"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        if let Some(cid) = body["conversation_id"].as_str().filter(|s| !s.is_empty()) {
            if cid != conversation_id {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    "conversation_id does not match the proposal's conversation",
                ));
            }
        }
        // Published proposal: dry-run the exact published revision.
        if proposal["status"].as_str() == Some("published") {
            let template_id = proposal["workflow_template_id"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            let revision = fetch_one(
                &st.pool,
                "SELECT * FROM workflow_template_revisions WHERE id = ?",
                &[proposal["workflow_template_revision_id"].clone()],
            )
            .await?
            .ok_or_else(|| not_found("workflow template revision"))?;
            let stored = crate::handler_registry::all_registered(st, owner_id).await?;
            let definition = parse_template_with_handlers(&revision["definition_json"], &stored)
                .map_err(typed_errors)?;
            validate_template_with_handlers(&definition, &stored).map_err(typed_errors)?;
            return Ok(DrySource {
                kind: "proposal",
                proposal: Some(proposal),
                template_id,
                revision,
                definition,
                conversation_id,
            });
        }
        // Validated proposal: auto-pin script handlers from the
        // current registry (as publish would) and materialize an
        // archived draft revision. Nothing is published.
        let current = crate::handler_registry::current_registered(st, owner_id).await?;
        let mut definition = parse_template_with_handlers(&proposal["definition_json"], &current)
            .map_err(typed_errors)?;
        crate::handler_registry::auto_pin(&mut definition, &current)?;
        validate_template_with_handlers(&definition, &current).map_err(typed_errors)?;
        let (template_id, revision) =
            materialize_proposal_revision(st, owner_id, &proposal, &definition).await?;
        return Ok(DrySource {
            kind: "proposal",
            proposal: Some(proposal),
            template_id,
            revision,
            definition,
            conversation_id,
        });
    }
    let template_id = body["template_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            err(
                StatusCode::BAD_REQUEST,
                "proposal_id or template_id is required",
            )
        })?
        .to_string();
    let conversation_id = body["conversation_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err(StatusCode::BAD_REQUEST, "conversation_id is required"))?
        .to_string();
    owned_template(st, owner_id, &template_id).await?;
    let revision = match body["template_revision_id"]
        .as_str()
        .filter(|s| !s.is_empty())
    {
        Some(rid) => fetch_one(
            &st.pool,
            "SELECT * FROM workflow_template_revisions \
             WHERE id = ? AND workflow_template_id = ?",
            &[json!(rid), json!(template_id)],
        )
        .await?
        .ok_or_else(|| not_found("workflow template revision"))?,
        None => fetch_one(
            &st.pool,
            "SELECT * FROM workflow_template_revisions \
             WHERE workflow_template_id = ? AND status = 'published' \
             ORDER BY revision DESC LIMIT 1",
            &[json!(template_id)],
        )
        .await?
        .ok_or_else(|| {
            unprocessable(
                "workflow template has no published revision; pass \
                 template_revision_id to dry-run a draft revision",
            )
        })?,
    };
    let stored = crate::handler_registry::all_registered(st, owner_id).await?;
    let definition = parse_template_with_handlers(&revision["definition_json"], &stored)
        .map_err(typed_errors)?;
    validate_template_with_handlers(&definition, &stored).map_err(typed_errors)?;
    if template_content_hash(&definition) != revision["content_hash"].as_str().unwrap_or("") {
        return Err(err(
            StatusCode::CONFLICT,
            "stored definition does not match its content hash",
        ));
    }
    Ok(DrySource {
        kind: "template_revision",
        proposal: None,
        template_id,
        revision,
        definition,
        conversation_id,
    })
}

pub(crate) async fn create_dry_run_inner(
    st: AppState,
    owner_id: String,
    body: Value,
    idempotency_key: Option<String>,
) -> Result<(StatusCode, Value), ApiError> {
    gate(&st)?;
    if !body.is_object() {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "request body must be an object",
        ));
    }
    let policy = body["agent_task_policy"].as_str().unwrap_or("mock");
    if !matches!(policy, "mock" | "readonly") {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "agent_task_policy must be mock|readonly",
        ));
    }
    let policy = policy.to_string();
    let retain = body["retain_sandbox"].as_bool().unwrap_or(false);
    let params = body.get("params").cloned().unwrap_or_else(|| json!({}));
    if !params.is_object() {
        return Err(err(StatusCode::BAD_REQUEST, "params must be an object"));
    }
    // Idempotency (same contract as workflow runs, when a key is
    // supplied): same key + same canonical request replays the
    // existing dry run; a different request is a conflict.
    let canonical = json!({
        "proposal_id": body["proposal_id"],
        "template_id": body["template_id"],
        "template_revision_id": body["template_revision_id"],
        "conversation_id": body["conversation_id"],
        "params": params,
        "workspace_id": body["workspace_id"],
        "worktree_id": body["worktree_id"],
        "agent_task_policy": policy,
        "retain_sandbox": retain,
        "recorded_outputs": body["recorded_outputs"],
    });
    let request_hash = sha256_hex(canonical_json(&canonical).as_bytes());
    if let Some(key) = &idempotency_key {
        if let Some(existing) = fetch_one(
            &st.pool,
            "SELECT * FROM command_idempotency WHERE actor_id = ? \
             AND command_kind = ? AND idempotency_key = ?",
            &[json!(owner_id), json!(COMMAND_KIND), json!(key)],
        )
        .await?
        {
            if existing["request_hash"].as_str() != Some(request_hash.as_str()) {
                return Err(err(
                    StatusCode::CONFLICT,
                    "Idempotency-Key was already used with a different request",
                ));
            }
            let run_id = existing["workflow_run_id"].as_str().unwrap_or_default();
            let view = dry_view_for_run(&st, run_id)
                .await
                .ok_or_else(|| not_found("workflow dry run"))?;
            spawn_workflow_worker(st.clone(), run_id.to_string());
            return Ok((StatusCode::OK, view));
        }
    }
    sweep_retained_sandboxes(&st).await;
    let source = resolve_source(&st, &owner_id, &body).await?;
    let definition = &source.definition;
    // Unpinned script transitions cannot execute deterministically;
    // fail visibly before creating anything.
    for transition in &definition.transitions {
        if transition.handler_pin.is_none()
            && lookup_handler(&transition.handler_key, transition.handler_schema_version).is_none()
        {
            return Err(unprocessable(format!(
                "transition {} uses script handler {} without a handler pin; \
                 re-save the template/proposal against the current registry first",
                transition.key, transition.handler_key
            )));
        }
    }
    let normalized_params = validate_params(definition, &params).map_err(typed_errors)?;
    // Conversation + workspace binding (explicit ids win, else the
    // conversation binding — same rule as live runs).
    let conversation = fetch_one(
        &st.pool,
        "SELECT * FROM conversations WHERE id = ?",
        &[json!(source.conversation_id)],
    )
    .await?
    .ok_or_else(|| not_found("conversation"))?;
    if let Some(creator) = conversation["created_by_key_id"].as_str() {
        if creator != owner_id {
            return Err(not_found("conversation"));
        }
    }
    let mut workspace_id = body["workspace_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut worktree_id = body["worktree_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if workspace_id.is_none() && worktree_id.is_none() {
        workspace_id = conversation["primary_workspace_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        worktree_id = conversation["primary_worktree_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string);
    }
    let root_path: Option<String> = if let Some(wt) = &worktree_id {
        Some(
            fetch_one(
                &st.pool,
                "SELECT root_path FROM workspace_worktrees WHERE id = ?",
                &[json!(wt)],
            )
            .await?
            .ok_or_else(|| not_found("worktree"))?["root_path"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
        )
    } else if let Some(ws) = &workspace_id {
        Some(
            fetch_one(
                &st.pool,
                "SELECT root_path FROM workspaces WHERE id = ?",
                &[json!(ws)],
            )
            .await?
            .ok_or_else(|| not_found("workspace"))?["root_path"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
        )
    } else {
        None
    };
    // Classify every transition up front: the pinned input records
    // the classification, and workspace-needing transitions without
    // a bound workspace fail visibly before anything is created.
    let mut handler_pins = Vec::new();
    let mut needs_workspace: Vec<String> = Vec::new();
    for transition in &definition.transitions {
        let class = classify(&st, &owner_id, transition).await;
        if class.workspace != WorkspacePermission::None
            && matches!(class.kind, "builtin" | "script")
        {
            needs_workspace.push(transition.key.clone());
        }
        handler_pins.push(json!({
            "transition_key": transition.key,
            "handler_key": transition.handler_key,
            "handler_schema_version": transition.handler_schema_version,
            "handler_pin": transition.handler_pin,
            "effect_class": effect_str(class.effect),
            "mutating": class.mutating,
            "network": class.network,
            "workspace_permission": class.workspace.as_str(),
            "handler_kind": class.kind,
        }));
    }
    if root_path.is_none() && !needs_workspace.is_empty() {
        return Err(unprocessable(format!(
            "dry run needs a bound workspace: transition(s) {} read/write \
             workspace files, but no workspace/worktree is bound to the \
             conversation and none was passed. Bind a workspace (or pass \
             workspace_id) — the sandbox is snapshotted from it and the \
             original is never mutated.",
            needs_workspace.join(", ")
        )));
    }
    // Profile pins: resolve agent_task profiles at capture time.
    let mut profile_pins = Vec::new();
    for transition in &definition.transitions {
        if transition.handler_key != "raxor.agent_task" {
            continue;
        }
        let args = parse_agent_args(&transition.args).map_err(|f| {
            unprocessable(format!(
                "transition {} agent_task args invalid: {}",
                transition.key, f.message
            ))
        })?;
        let profile = match args.profile_revision {
            Some(rev) => {
                fetch_one(
                    &st.pool,
                    "SELECT * FROM profiles WHERE id = ? AND revision = ?",
                    &[json!(args.profile_id), json!(rev)],
                )
                .await?
            }
            None => {
                fetch_one(
                    &st.pool,
                    "SELECT * FROM profiles WHERE id = ? ORDER BY revision DESC LIMIT 1",
                    &[json!(args.profile_id)],
                )
                .await?
            }
        };
        profile_pins.push(json!({
            "transition_key": transition.key,
            "profile_id": args.profile_id,
            "profile_revision": profile
                .as_ref()
                .and_then(|p| p["revision"].as_i64())
                .map(|r| json!(r))
                .unwrap_or(Value::Null),
            "executor_kind": profile
                .as_ref()
                .and_then(|p| p["executor_kind"].as_str().map(str::to_string))
                .map(|k| json!(k))
                .unwrap_or(Value::Null),
            "subagent_profile": args.subagent_profile,
            "read_only": args.read_only,
            "tool_allowlist": args.tool_allowlist,
        }));
    }
    // Recorded outputs: source-chat capture, request overrides win.
    let mut recorded = match &source.proposal {
        Some(proposal) => recorded_outputs_from_proposal(&st, proposal)
            .await
            .as_object()
            .cloned()
            .unwrap_or_default(),
        None => Map::new(),
    };
    for (key, value) in normalize_recorded_outputs(body.get("recorded_outputs"))? {
        recorded.insert(key, value);
    }
    // Sandbox snapshot (blocking git/fs work off the async worker).
    let dry_run_id = new_id();
    let run_id = new_id();
    let lake_dir = st.cfg.lake_dir.clone();
    let prepared = {
        let root = root_path.clone().map(PathBuf::from);
        let id = dry_run_id.clone();
        tokio::task::spawn_blocking(move || {
            prepare_sandbox(&lake_dir, &id, root.as_deref(), retain)
        })
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(unprocessable)?
    };
    // Pinned input capture. Excludes run/dry ids and timestamps so
    // the same capture over the same workspace state hashes
    // identically (reproducibility; Wave C compares against it).
    let definition_hash = template_content_hash(definition);
    let source_prompt_hash = match &source.proposal {
        Some(proposal) => proposal["source_hash"].clone(),
        None => normalized_params
            .get("prompt")
            .and_then(|p| p.as_str())
            .map(|p| json!(sha256_hex(p.as_bytes())))
            .unwrap_or(Value::Null),
    };
    let pinned_input = json!({
        "schema_version": DRY_RUN_INPUT_SCHEMA,
        "source": {
            "kind": source.kind,
            "proposal_id": source.proposal.as_ref().map(|p| p["id"].clone())
                .unwrap_or(Value::Null),
            "proposal_status": source.proposal.as_ref().map(|p| p["status"].clone())
                .unwrap_or(Value::Null),
            "proposal_definition_hash": source.proposal.as_ref()
                .map(|p| p["definition_hash"].clone()).unwrap_or(Value::Null),
            "template_id": source.template_id,
            "template_revision_id": source.revision["id"],
            "template_revision": source.revision["revision"],
            "template_revision_status": source.revision["status"],
            "definition_hash": definition_hash,
            "conversation_id": source.conversation_id,
            "source_hash": source.proposal.as_ref().map(|p| p["source_hash"].clone())
                .unwrap_or(Value::Null),
            "source_scope": source.proposal.as_ref()
                .map(|p| p["source_scope_json"].clone()).unwrap_or(Value::Null),
            "scope_kind": source.proposal.as_ref().map(|p| p["scope_kind"].clone())
                .unwrap_or(Value::Null),
            "source_prompt_hash": source_prompt_hash,
            "classifications": source.proposal.as_ref()
                .map(|p| p["classifications_json"].clone()).unwrap_or(json!([])),
        },
        "params": normalized_params,
        "params_hash": sha256_hex(canonical_json(&normalized_params).as_bytes()),
        "workspace": {
            "workspace_id": workspace_id,
            "worktree_id": worktree_id,
            "root_path": root_path,
            "snapshot_kind": prepared.sandbox_json["kind"],
            "git": prepared.sandbox_json["git"],
            "baseline_file_count": prepared.sandbox_json["baseline_file_count"],
            "baseline_total_bytes": prepared.sandbox_json["baseline_total_bytes"],
        },
        "profile_pins": profile_pins,
        "handler_pins": handler_pins,
        "agent_task_policy": policy,
        "admission": "skipped_in_dry_run",
        "recorded_outputs": Value::Object(recorded),
        "retain_sandbox": retain,
    });
    let pinned_input_hash = sha256_hex(canonical_json(&pinned_input).as_bytes());
    // Creation transaction: run + initial tokens + created event +
    // dry-run record + idempotency, atomically.
    let now = now_rfc3339();
    let proposal_id = source
        .proposal
        .as_ref()
        .and_then(|p| p["id"].as_str().map(str::to_string));
    let mut conn = begin_txn(&st).await?;
    let created = async {
        if let Some(key) = &idempotency_key {
            if let Some(existing) = fetch_one_conn(
                &st,
                &mut conn,
                "SELECT * FROM command_idempotency WHERE actor_id = ? \
                 AND command_kind = ? AND idempotency_key = ?",
                &[json!(owner_id), json!(COMMAND_KIND), json!(key)],
            )
            .await?
            {
                return Ok::<Option<String>, anyhow::Error>(Some(
                    existing["workflow_run_id"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                ));
            }
        }
        exec_conn(
            &st,
            &mut conn,
            "INSERT INTO workflow_runs (id, owner_id, conversation_id, \
             workflow_template_id, workflow_template_revision_id, \
             template_revision, template_hash, status, params_json, \
             workspace_id, worktree_id, event_sequence, created_by, created_at, \
             process_epoch, monotonic_start_nanos, timing_provenance, \
             timing_quality, mode, proposal_id) \
             VALUES (?,?,?,?,?,?,?,'queued',?,?,?,0,?,?,?,?,?,?,'dry_run',?)",
            &[
                json!(run_id),
                json!(owner_id),
                json!(source.conversation_id),
                json!(source.template_id),
                source.revision["id"].clone(),
                source.revision["revision"].clone(),
                json!(definition_hash),
                json!(normalized_params.to_string()),
                workspace_id
                    .clone()
                    .map(|w| json!(w))
                    .unwrap_or(Value::Null),
                worktree_id.clone().map(|w| json!(w)).unwrap_or(Value::Null),
                json!(owner_id),
                json!(now),
                json!(process_epoch()),
                json!(monotonic_nanos()),
                json!("server_measured"),
                json!("measured"),
                proposal_id.clone().map(|p| json!(p)).unwrap_or(Value::Null),
            ],
        )
        .await?;
        let run_row = fetch_one_conn(
            &st,
            &mut conn,
            "SELECT * FROM workflow_runs WHERE id = ?",
            &[json!(run_id)],
        )
        .await?
        .ok_or_else(|| anyhow::anyhow!("dry run insert failed"))?;
        let sequence = append_event(
            &st,
            &mut conn,
            &run_row,
            "WorkflowRunCreated",
            json!({
                "status": "queued",
                "mode": "dry_run",
                "dry_run_id": dry_run_id,
                "proposal_id": proposal_id,
                "template_id": source.template_id,
                "template_revision_id": source.revision["id"],
                "template_revision": source.revision["revision"],
                "template_hash": definition_hash,
                "agent_task_policy": policy,
                "pinned_input_hash": pinned_input_hash,
                "sandbox_kind": prepared.sandbox_json["kind"],
            }),
            Some(&owner_id),
            None,
            None,
        )
        .await?;
        for place in definition.start_places() {
            exec_conn(
                &st,
                &mut conn,
                "INSERT INTO workflow_tokens (id, workflow_run_id, token_key, \
                 place_key, state, payload_json, provenance_json, created_at, \
                 updated_at) VALUES (?,?,?,?,'active',?,?,?,?)",
                &[
                    json!(new_id()),
                    json!(run_id),
                    json!(format!("initial:{}", place.key)),
                    json!(place.key),
                    json!(normalized_params.to_string()),
                    json!(json!({
                        "event_sequence": sequence,
                        "process_epoch": process_epoch(),
                        "monotonic_nanos": monotonic_nanos(),
                        "mode": "dry_run",
                    })
                    .to_string()),
                    json!(now_rfc3339()),
                    json!(now_rfc3339()),
                ],
            )
            .await?;
        }
        exec_conn(
            &st,
            &mut conn,
            "INSERT INTO workflow_dry_runs (id, owner_id, workflow_run_id, \
             conversation_id, proposal_id, workflow_template_id, \
             workflow_template_revision_id, definition_hash, status, \
             agent_task_policy, pinned_input_json, pinned_input_hash, \
             sandbox_json, baseline_manifest_json, retain_sandbox, \
             created_at, started_at) \
             VALUES (?,?,?,?,?,?,?,?, 'running', ?,?,?,?,?,?,?,?)",
            &[
                json!(dry_run_id),
                json!(owner_id),
                json!(run_id),
                json!(source.conversation_id),
                proposal_id.clone().map(|p| json!(p)).unwrap_or(Value::Null),
                json!(source.template_id),
                source.revision["id"].clone(),
                json!(definition_hash),
                json!(policy),
                json!(pinned_input.to_string()),
                json!(pinned_input_hash),
                json!(prepared.sandbox_json.to_string()),
                json!(prepared.baseline_manifest.to_string()),
                json!(if retain { 1 } else { 0 }),
                json!(now),
                json!(now),
            ],
        )
        .await?;
        if let Some(key) = &idempotency_key {
            exec_conn(
                &st,
                &mut conn,
                "INSERT INTO command_idempotency (actor_id, command_kind, \
                 idempotency_key, request_hash, workflow_run_id, created_at) \
                 VALUES (?,?,?,?,?,?)",
                &[
                    json!(owner_id),
                    json!(COMMAND_KIND),
                    json!(key),
                    json!(request_hash),
                    json!(run_id),
                    json!(now_rfc3339()),
                ],
            )
            .await?;
        }
        Ok(None)
    }
    .await;
    match created {
        Ok(None) => {
            commit(&mut conn).await?;
            if let Ok(run) = owned_run(&st, &owner_id, &run_id).await {
                create_workflow_chat_projection(&st, &run).await;
            }
            spawn_workflow_worker(st.clone(), run_id.clone());
            let view = dry_view_for_run(&st, &run_id)
                .await
                .ok_or_else(|| not_found("workflow dry run"))?;
            Ok((StatusCode::CREATED, view))
        }
        Ok(Some(existing_run_id)) => {
            rollback(&mut conn).await;
            let sandbox = prepared.sandbox_json.clone();
            let _ = tokio::task::spawn_blocking(move || cleanup_sandbox(&sandbox)).await;
            let view = dry_view_for_run(&st, &existing_run_id)
                .await
                .ok_or_else(|| not_found("workflow dry run"))?;
            Ok((StatusCode::OK, view))
        }
        Err(e) => {
            rollback(&mut conn).await;
            let sandbox = prepared.sandbox_json.clone();
            let _ = tokio::task::spawn_blocking(move || cleanup_sandbox(&sandbox)).await;
            Err(e.into())
        }
    }
}

// ---------- view + finalization ----------

fn transition_views(executions: &[Value], definition: &Value) -> Vec<Value> {
    let label_of = |key: &str| -> String {
        definition["transitions"]
            .as_array()
            .and_then(|ts| ts.iter().find(|t| t["key"].as_str() == Some(key)))
            .and_then(|t| t["label"].as_str().map(str::to_string))
            .unwrap_or_else(|| key.to_string())
    };
    executions
        .iter()
        .map(|e| {
            let anchor = &e["output_json"]["_dry_run"];
            json!({
                "transition_key": e["transition_key"],
                "label": label_of(e["transition_key"].as_str().unwrap_or("")),
                "handler_key": e["handler_key"],
                "status": e["status"],
                "attempt": e["attempt"],
                "output": e["output_json"],
                "error": e["error_json"],
                "error_class": e["error_class"],
                "mocked": anchor["mocked"].as_bool().unwrap_or(false),
                "recorded": anchor["recorded"].as_bool().unwrap_or(false),
                "approval_needed": anchor["approval_needed"].as_bool().unwrap_or(false),
                "effect_class": anchor["effect_class"],
                "executed_in_sandbox": anchor["executed_in_sandbox"].as_bool().unwrap_or(false),
                "reason": anchor["reason"],
                "started_at": e["started_at"],
                "completed_at": e["completed_at"],
                "execution_elapsed_ms": e["execution_elapsed_ms"],
            })
        })
        .collect()
}

/// Inspectable dry-run record: pinned input, sandbox, per-transition
/// status/output/mock flags (live while running), final output,
/// workspace diff, timing/usage, human failure. This is the data
/// Wave C equivalence/repair will compare against.
pub async fn dry_view(st: &AppState, row: &Value) -> Value {
    let run_id = row["workflow_run_id"].as_str().unwrap_or_default();
    let run = fetch_one(
        &st.pool,
        "SELECT * FROM workflow_runs WHERE id = ?",
        &[json!(run_id)],
    )
    .await
    .ok()
    .flatten()
    .unwrap_or(Value::Null);
    let executions = fetch_all(
        &st.pool,
        "SELECT * FROM transition_executions WHERE workflow_run_id = ? \
         ORDER BY created_at, transition_key, attempt",
        &[json!(run_id)],
    )
    .await
    .unwrap_or_default();
    let definition = fetch_one(
        &st.pool,
        "SELECT definition_json FROM workflow_template_revisions WHERE id = ?",
        &[row["workflow_template_revision_id"].clone()],
    )
    .await
    .ok()
    .flatten()
    .map(|r| r["definition_json"].clone())
    .unwrap_or(Value::Null);
    let transitions = transition_views(&executions, &definition);
    let mocked: Vec<Value> = transitions
        .iter()
        .filter(|t| t["mocked"] == json!(true))
        .map(|t| t["transition_key"].clone())
        .collect();
    let usage_rows = fetch_all(
        &st.pool,
        "SELECT * FROM usage_records WHERE workflow_run_id = ? \
         ORDER BY timestamp_ms, request_order, id",
        &[json!(run_id)],
    )
    .await
    .unwrap_or_default();
    let usage_records: Vec<raxor_execution::UsageRecord> = usage_rows
        .iter()
        .map(crate::telemetry::row_to_usage_record)
        .collect();
    let result = &row["result_json"];
    json!({
        "id": row["id"],
        "dry_run_id": row["id"],
        "type": "workflow_dry_run",
        "mode": "dry_run",
        "workflow_run_id": row["workflow_run_id"],
        "conversation_id": row["conversation_id"],
        "proposal_id": row["proposal_id"],
        "template_id": row["workflow_template_id"],
        "workflow_template_id": row["workflow_template_id"],
        "template_revision_id": row["workflow_template_revision_id"],
        "workflow_template_revision_id": row["workflow_template_revision_id"],
        "definition_hash": row["definition_hash"],
        "status": row["status"],
        "run_status": run["status"],
        "agent_task_policy": row["agent_task_policy"],
        "pinned_input": row["pinned_input_json"],
        "pinned_input_hash": row["pinned_input_hash"],
        "sandbox": row["sandbox_json"],
        "transitions": transitions,
        "mocked_transitions": mocked,
        "approval_needed_transitions": mocked,
        "final_output": result["final_output"],
        "diff": row["diff_json"],
        "result": row["result_json"],
        "failure": row["failure_json"],
        "timing": {
            "queue_wait_ms": run["queue_wait_ms"],
            "execution_elapsed_ms": run["execution_elapsed_ms"],
            "approval_wait_ms": run["approval_wait_ms"],
            "retry_delay_ms": run["retry_delay_ms"],
            "total_elapsed_ms": run["total_elapsed_ms"],
            "provenance": run["timing_provenance"],
            "quality": run["timing_quality"],
        },
        "usage": crate::telemetry::usage_summary_json(&usage_records),
        "retain_sandbox": row["retain_sandbox"].as_i64() == Some(1),
        "sandbox_cleaned_at": row["sandbox_cleaned_at"],
        "created_at": row["created_at"],
        "started_at": row["started_at"],
        "completed_at": row["completed_at"],
    })
}

pub async fn dry_view_for_run(st: &AppState, run_id: &str) -> Option<Value> {
    let row = fetch_one(
        &st.pool,
        "SELECT * FROM workflow_dry_runs WHERE workflow_run_id = ?",
        &[json!(run_id)],
    )
    .await
    .ok()
    .flatten()?;
    Some(dry_view(st, &row).await)
}

/// Terminal dry-run finalization, called by the workflow driver
/// after every drive: capture the sandbox diff against the baseline
/// manifest, assemble the result (final output, per-transition
/// outcomes, mock/approval lists, timing/usage, human failure),
/// then clean up or retain the sandbox per policy. Idempotent.
pub async fn finalize_if_terminal(st: &AppState, run_id: &str) {
    let Some(row) = fetch_one(
        &st.pool,
        "SELECT * FROM workflow_dry_runs WHERE workflow_run_id = ?",
        &[json!(run_id)],
    )
    .await
    .ok()
    .flatten() else {
        return;
    };
    if matches!(
        row["status"].as_str(),
        Some("completed" | "failed" | "cancelled")
    ) {
        return;
    }
    let Some(run) = fetch_one(
        &st.pool,
        "SELECT * FROM workflow_runs WHERE id = ?",
        &[json!(run_id)],
    )
    .await
    .ok()
    .flatten() else {
        return;
    };
    let run_status = run["status"].as_str().unwrap_or_default().to_string();
    if !matches!(run_status.as_str(), "completed" | "failed" | "cancelled") {
        return;
    }
    let sandbox = row["sandbox_json"].clone();
    let baseline = row["baseline_manifest_json"].clone();
    let workspace_root = sandbox["workspace_root"]
        .as_str()
        .map(PathBuf::from)
        .unwrap_or_default();
    let retain = row["retain_sandbox"].as_i64() == Some(1);
    let (diff, cleaned) = {
        let sandbox = sandbox.clone();
        tokio::task::spawn_blocking(move || {
            let current = if workspace_root.is_dir() {
                manifest(&workspace_root)
            } else {
                json!({"entries": {}, "file_count": 0, "total_bytes": 0,
                       "truncated": true, "sandbox_missing": true})
            };
            let mut diff = diff_manifests(&baseline, &current);
            if current["sandbox_missing"] == json!(true) {
                diff["sandbox_missing"] = json!(true);
            }
            // Git summary against HEAD (includes pre-existing dirty
            // state; the manifest diff above is the dry-run delta).
            if sandbox["kind"].as_str() == Some("git_worktree") {
                if let Some(repo) = sandbox["repo_path"].as_str() {
                    let repo = FsPath::new(repo);
                    if repo.is_dir() {
                        diff["git_status_porcelain"] = json!(git_text(
                            repo,
                            &["status", "--porcelain=v1", "--untracked-files=all"],
                        )
                        .map(|s| s.lines().map(str::to_string).collect::<Vec<_>>())
                        .unwrap_or_default());
                        diff["git_diff_stat_vs_head"] =
                            json!(git_text(repo, &["diff", "--stat", "HEAD"]));
                    }
                }
            }
            let cleaned = if retain {
                false
            } else {
                cleanup_sandbox(&sandbox);
                true
            };
            (diff, cleaned)
        })
        .await
        .unwrap_or_else(|_| (json!({"error": "diff capture failed"}), false))
    };
    // Final output: active tokens at end places, else the last
    // completed transition output.
    let definition = fetch_one(
        &st.pool,
        "SELECT definition_json FROM workflow_template_revisions WHERE id = ?",
        &[row["workflow_template_revision_id"].clone()],
    )
    .await
    .ok()
    .flatten()
    .map(|r| r["definition_json"].clone())
    .unwrap_or(Value::Null);
    let tokens = fetch_all(
        &st.pool,
        "SELECT * FROM workflow_tokens WHERE workflow_run_id = ? AND state = 'active'",
        &[json!(run_id)],
    )
    .await
    .unwrap_or_default();
    let end_places: Vec<String> = definition["places"]
        .as_array()
        .map(|places| {
            places
                .iter()
                .filter(|p| p["is_end"] == json!(true))
                .filter_map(|p| p["key"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let end_tokens: Vec<Value> = tokens
        .iter()
        .filter(|t| {
            t["place_key"]
                .as_str()
                .map(|k| end_places.iter().any(|e| e == k))
                .unwrap_or(false)
        })
        .map(|t| json!({"place_key": t["place_key"], "payload": t["payload_json"]}))
        .collect();
    let executions = fetch_all(
        &st.pool,
        "SELECT * FROM transition_executions WHERE workflow_run_id = ? \
         ORDER BY created_at, transition_key, attempt",
        &[json!(run_id)],
    )
    .await
    .unwrap_or_default();
    let transitions = transition_views(&executions, &definition);
    let final_output = if end_tokens.len() == 1 {
        end_tokens[0]["payload"].clone()
    } else if !end_tokens.is_empty() {
        json!({ "end_tokens": end_tokens })
    } else {
        executions
            .iter()
            .rev()
            .find(|e| e["status"] == "completed" && !e["output_json"].is_null())
            .map(|e| e["output_json"].clone())
            .unwrap_or(Value::Null)
    };
    let failure = if run_status == "completed" {
        Value::Null
    } else {
        let message = run["failure_json"]["message"]
            .as_str()
            .map(str::to_string)
            .or_else(|| {
                executions
                    .iter()
                    .find(|e| e["status"] == "failed")
                    .and_then(|e| e["error_json"]["message"].as_str().map(str::to_string))
            })
            .unwrap_or_else(|| format!("dry run {run_status}"));
        json!({
            "message": message,
            "transition_key": run["failure_json"]["transition_key"],
            "error_class": run["failure_json"]["error_class"],
        })
    };
    let usage_rows = fetch_all(
        &st.pool,
        "SELECT * FROM usage_records WHERE workflow_run_id = ? \
         ORDER BY timestamp_ms, request_order, id",
        &[json!(run_id)],
    )
    .await
    .unwrap_or_default();
    let usage_records: Vec<raxor_execution::UsageRecord> = usage_rows
        .iter()
        .map(crate::telemetry::row_to_usage_record)
        .collect();
    let mocked: Vec<Value> = transitions
        .iter()
        .filter(|t| t["mocked"] == json!(true))
        .map(|t| t["transition_key"].clone())
        .collect();
    let result = json!({
        "schema_version": "raxor.workflow-dry-run-result.v1",
        "status": run_status,
        "final_output": final_output,
        "end_tokens": end_tokens,
        "transitions": transitions,
        "mocked_transitions": mocked,
        "approval_needed_transitions": mocked,
        "diff_counts": diff["counts"],
        "failure": failure,
        "timing": {
            "queue_wait_ms": run["queue_wait_ms"],
            "execution_elapsed_ms": run["execution_elapsed_ms"],
            "total_elapsed_ms": run["total_elapsed_ms"],
            "quality": run["timing_quality"],
        },
        "usage": crate::telemetry::usage_summary_json(&usage_records),
        "pinned_input_hash": row["pinned_input_hash"],
        "sandbox_cleaned": cleaned,
        "sandbox_retained": retain && !cleaned,
    });
    let now = now_rfc3339();
    let mut sandbox_after = sandbox.clone();
    sandbox_after["cleaned"] = json!(cleaned);
    let updated = crate::db::execute(
        &st.pool,
        "UPDATE workflow_dry_runs SET status = ?, diff_json = ?, \
         result_json = ?, failure_json = ?, sandbox_json = ?, \
         sandbox_cleaned_at = ?, completed_at = ? \
         WHERE id = ? AND status = 'running'",
        &[
            json!(run_status),
            json!(diff.to_string()),
            json!(result.to_string()),
            if failure.is_null() {
                Value::Null
            } else {
                json!(failure.to_string())
            },
            json!(sandbox_after.to_string()),
            if cleaned {
                json!(now.clone())
            } else {
                Value::Null
            },
            json!(now),
            row["id"].clone(),
        ],
    )
    .await
    .unwrap_or(0);
    if updated > 0 {
        let _ = crate::workflows::append_event_standalone(
            st,
            run_id,
            if run_status == "completed" {
                "WorkflowDryRunCompleted"
            } else {
                "WorkflowDryRunFailed"
            },
            json!({
                "dry_run_id": row["id"],
                "status": run_status,
                "mocked_transitions": mocked,
                "diff_counts": diff["counts"],
                "sandbox_cleaned": cleaned,
                "sandbox_retained": retain && !cleaned,
            }),
            None,
            None,
        )
        .await;
        crate::workflows::sync_workflow_chat_projection(st, run_id).await;
    }
}

// ---------- endpoints ----------

fn idempotency_key(headers: &HeaderMap) -> Option<String> {
    headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s.len() <= 256)
}

/// POST /api/v1/workflow-dry-runs {proposal_id | template_id
/// (+template_revision_id), conversation_id, params?,
/// workspace_id?, worktree_id?, agent_task_policy?: mock|readonly,
/// recorded_outputs?, retain_sandbox?}
pub async fn create_dry_run(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult {
    let owner_id = owner(&identity)?;
    let (status, view) =
        create_dry_run_inner(st, owner_id, body, idempotency_key(&headers)).await?;
    Ok((status, Json(view)).into_response())
}

/// POST /api/v1/workflow-proposals/{id}/dry-run {params?, ...}
pub async fn dry_run_proposal(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(mut body): Json<Value>,
) -> ApiResult {
    let owner_id = owner(&identity)?;
    if !body.is_object() {
        body = json!({});
    }
    body["proposal_id"] = json!(id);
    let (status, view) =
        create_dry_run_inner(st, owner_id, body, idempotency_key(&headers)).await?;
    Ok((status, Json(view)).into_response())
}

/// POST /api/v1/workflow-templates/{id}/dry-run
/// {conversation_id, template_revision_id?, params?, ...}
pub async fn dry_run_template(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(mut body): Json<Value>,
) -> ApiResult {
    let owner_id = owner(&identity)?;
    if !body.is_object() {
        body = json!({});
    }
    body["template_id"] = json!(id);
    let (status, view) =
        create_dry_run_inner(st, owner_id, body, idempotency_key(&headers)).await?;
    Ok((status, Json(view)).into_response())
}

pub async fn list_dry_runs(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let mut sql = "SELECT * FROM workflow_dry_runs WHERE owner_id = ?".to_string();
    let mut binds = vec![json!(owner_id)];
    for (param, column) in [
        ("conversation_id", "conversation_id"),
        ("proposal_id", "proposal_id"),
        ("template_id", "workflow_template_id"),
        ("workflow_run_id", "workflow_run_id"),
    ] {
        if let Some(value) = q.get(param) {
            sql.push_str(&format!(" AND {column} = ?"));
            binds.push(json!(value));
        }
    }
    sql.push_str(" ORDER BY created_at DESC LIMIT 200");
    let rows = fetch_all(&st.pool, &sql, &binds).await?;
    let mut items = Vec::new();
    for row in &rows {
        items.push(dry_view(&st, row).await);
    }
    Ok(Json(json!({ "items": items })).into_response())
}

async fn owned_dry_run(st: &AppState, owner_id: &str, id: &str) -> Result<Value, ApiError> {
    fetch_one(
        &st.pool,
        "SELECT * FROM workflow_dry_runs WHERE id = ? AND owner_id = ?",
        &[json!(id), json!(owner_id)],
    )
    .await?
    .ok_or_else(|| not_found("workflow dry run"))
}

pub async fn get_dry_run(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let row = owned_dry_run(&st, &owner_id, &id).await?;
    Ok(Json(dry_view(&st, &row).await).into_response())
}

/// DELETE /api/v1/workflow-dry-runs/{id}/sandbox — remove a retained
/// sandbox (idempotent; the dry-run record and diff remain).
pub async fn delete_dry_sandbox(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let row = owned_dry_run(&st, &owner_id, &id).await?;
    if row["status"].as_str() == Some("running") {
        return Err(err(
            StatusCode::CONFLICT,
            "dry run is still running; its sandbox cannot be removed yet",
        ));
    }
    if row["sandbox_cleaned_at"].is_null() {
        let sandbox = row["sandbox_json"].clone();
        let _ = tokio::task::spawn_blocking(move || cleanup_sandbox(&sandbox)).await;
        crate::db::execute(
            &st.pool,
            "UPDATE workflow_dry_runs SET sandbox_cleaned_at = ? WHERE id = ?",
            &[json!(now_rfc3339()), json!(id)],
        )
        .await?;
    }
    let row = owned_dry_run(&st, &owner_id, &id).await?;
    Ok(Json(dry_view(&st, &row).await).into_response())
}

#[cfg(test)]
mod snapshot_cap_tests {
    use super::*;

    #[test]
    fn caps_from_env_lookup() {
        let caps = SnapshotCaps::from_lookup(|k| match k {
            "RAXOR_SNAPSHOT_MAX_FILES" => Some("10".into()),
            "RAXOR_SNAPSHOT_MAX_BYTES" => Some("1024".into()),
            _ => None,
        });
        assert_eq!(caps.max_files, 10);
        assert_eq!(caps.max_bytes, 1024);
        let caps = SnapshotCaps::from_lookup(|_| None);
        assert_eq!(caps.max_files, MAX_SNAPSHOT_FILES);
        assert_eq!(caps.max_bytes, MAX_SNAPSHOT_BYTES);
    }

    #[test]
    fn git_snapshot_size_cap_preflight() {
        let dir = std::env::temp_dir().join(format!("raxor-snap-{}", new_id()));
        let ws = dir.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("big.bin"), vec![b'x'; 4096]).unwrap();
        for args in [
            vec!["init", "-b", "main"],
            vec!["add", "-A"],
            vec!["commit", "-m", "x"],
        ] {
            let out = std::process::Command::new("git")
                .args(&args)
                .current_dir(&ws)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@localhost")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@localhost")
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}");
        }
        let lake = dir.join("lake");
        let err = prepare_sandbox_with_caps(
            &lake,
            "cap-test",
            Some(&ws),
            false,
            SnapshotCaps {
                max_files: 100,
                max_bytes: 1024,
            },
        )
        .err()
        .expect("oversized git workspace must fail the snapshot cap");
        assert!(err.contains("snapshot exceeds caps"), "{err}");
        // Within caps it prepares.
        let ok = prepare_sandbox_with_caps(
            &lake,
            "cap-ok",
            Some(&ws),
            false,
            SnapshotCaps {
                max_files: 100,
                max_bytes: 1024 * 1024,
            },
        )
        .unwrap();
        assert_eq!(ok.sandbox_json["kind"], json!("git_worktree"));
        assert_eq!(ok.sandbox_json["caps"]["max_bytes"], json!(1024 * 1024));
        cleanup_sandbox(&ok.sandbox_json);
    }
}
