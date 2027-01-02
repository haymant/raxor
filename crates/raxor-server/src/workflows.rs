//! Executable workflows (WORKFLOW-ADR Slice 1 + Pilot §15.8-12).
//! Deterministic handlers run in-process; `raxor.agent_task` claims
//! pin an ACP profile revision + session record, transmit an explicit
//! bounded context package, and cross-link child task / provider run
//! / tool calls / gates / artifacts. Unknown external effects are
//! reconciled (§12), never blindly replayed.
//!
//! Flag-gated (on by default, `RAXOR_WORKFLOWS=0` disables): with the flag off every handler
//! here answers 404 and the projection path is untouched. Templates
//! are per-owner (no sharing); secrets are references only (enforced
//! in `raxor-workflow` validation). A deterministic-only run creates
//! a `workflow_runs` row and no `runs`/ACP-session row. The worker
//! claims a transition in one transaction, executes the registered
//! deterministic handler outside it, and commits token moves +
//! transition status + events atomically in a second transaction,
//! allocating event sequence from the `workflow_runs` counter under
//! `BEGIN IMMEDIATE` (SQLite) / `SELECT … FOR UPDATE` (Postgres).
use crate::auth::AuthIdentity;
use crate::db::{bind_value, fetch_all, fetch_one, is_postgres, row_to_json, translate_for};
use crate::routes::{err, not_found, ApiError, ApiResult};
use crate::AppState;
use axum::{
    extract::{Extension, Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse,
    },
    Json,
};
use raxor_core::{new_id, now_rfc3339};
use raxor_workflow::template::*;
use serde_json::{json, Map, Value};
type AnyConnection = sqlx::pool::PoolConnection<sqlx::Any>;
use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::time::{Duration, Instant};

const EVENT_SCHEMA: &str = "raxor.event.v1";
const COMMAND_KIND: &str = "workflow_run_create";

pub(crate) fn process_epoch() -> &'static str {
    static EPOCH: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    EPOCH.get_or_init(new_id)
}
pub(crate) fn monotonic_nanos() -> String {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START
        .get_or_init(Instant::now)
        .elapsed()
        .as_nanos()
        .to_string()
}

fn monotonic_ms_now() -> u64 {
    monotonic_nanos().parse::<u128>().unwrap_or(0) as u64 / 1_000_000
}

/// Wave R4 timing finalize for one execution + its task, inside
/// the caller's transaction. Elapsed is same-epoch monotonic only:
/// a claim left by a previous process epoch finalizes with
/// `execution_elapsed_ms = NULL` and quality
/// `unknown_cross_epoch` — never a subtracted guess.
async fn finalize_timing_conn(
    st: &AppState,
    conn: &mut AnyConnection,
    execution_id: &str,
    task_id: &str,
    retry_delay_ms: Option<i64>,
) -> anyhow::Result<()> {
    let row = fetch_one_conn(
        st,
        conn,
        "SELECT process_epoch, monotonic_start_nanos, queue_wait_ms, \
         approval_wait_ms FROM transition_executions WHERE id = ?",
        &[json!(execution_id)],
    )
    .await?;
    let Some(row) = row else { return Ok(()) };
    let end_nanos = monotonic_nanos();
    let same_epoch = row["process_epoch"].as_str() == Some(process_epoch());
    let elapsed_ms: Option<i64> = if same_epoch {
        let start: u128 = row["monotonic_start_nanos"]
            .as_str()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let end: u128 = end_nanos.parse().unwrap_or(0);
        end.checked_sub(start).map(|ns| (ns / 1_000_000) as i64)
    } else {
        None
    };
    let approval_ms = row["approval_wait_ms"].as_i64().unwrap_or(0);
    let active_ms = elapsed_ms.map(|e| (e - approval_ms).max(0));
    let queue_ms = row["queue_wait_ms"].as_i64();
    let total_ms = match (queue_ms, elapsed_ms) {
        (Some(q), Some(e)) => Some(q + e),
        _ => None,
    };
    let quality = if !same_epoch {
        "unknown_cross_epoch"
    } else if queue_ms.is_none() {
        "partial_queue_unknown"
    } else {
        "measured"
    };
    for (table, id) in [("transition_executions", execution_id), ("tasks", task_id)] {
        exec_conn(
            st,
            conn,
            &format!(
                "UPDATE {table} SET execution_elapsed_ms = ?, \
                 active_execution_ms = ?, approval_wait_ms = ?, \
                 retry_delay_ms = COALESCE(?, retry_delay_ms, 0), \
                 total_elapsed_ms = ?, monotonic_end_nanos = ?, \
                 timing_provenance = 'server_measured', \
                 timing_quality = ? WHERE id = ?"
            ),
            &[
                elapsed_ms.map(|v| json!(v)).unwrap_or(Value::Null),
                active_ms.map(|v| json!(v)).unwrap_or(Value::Null),
                json!(approval_ms),
                retry_delay_ms.map(|v| json!(v)).unwrap_or(Value::Null),
                total_ms.map(|v| json!(v)).unwrap_or(Value::Null),
                json!(end_nanos.clone()),
                json!(quality),
                json!(id),
            ],
        )
        .await?;
    }
    Ok(())
}

/// Finalize timing for a child task row only (subagent children
/// share the parent transition execution).
async fn finalize_task_timing(st: &AppState, task_id: &str) {
    let Ok(Some(row)) = fetch_one(
        &st.pool,
        "SELECT process_epoch, monotonic_start_nanos, approval_wait_ms \
         FROM tasks WHERE id = ?",
        &[json!(task_id)],
    )
    .await
    else {
        return;
    };
    let end_nanos = monotonic_nanos();
    let same_epoch = row["process_epoch"].as_str() == Some(process_epoch());
    let elapsed_ms: Option<i64> = if same_epoch {
        let start: u128 = row["monotonic_start_nanos"]
            .as_str()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let end: u128 = end_nanos.parse().unwrap_or(0);
        end.checked_sub(start).map(|ns| (ns / 1_000_000) as i64)
    } else {
        None
    };
    let approval_ms = row["approval_wait_ms"].as_i64().unwrap_or(0);
    let _ = crate::db::execute(
        &st.pool,
        "UPDATE tasks SET execution_elapsed_ms = ?, \
         active_execution_ms = ?, approval_wait_ms = ?, \
         retry_delay_ms = COALESCE(retry_delay_ms, 0), \
         total_elapsed_ms = ?, monotonic_end_nanos = ?, \
         timing_provenance = 'server_measured', timing_quality = ? \
         WHERE id = ?",
        &[
            elapsed_ms.map(|v| json!(v)).unwrap_or(Value::Null),
            elapsed_ms
                .map(|e| json!((e - approval_ms).max(0)))
                .unwrap_or(Value::Null),
            json!(approval_ms),
            elapsed_ms.map(|v| json!(v)).unwrap_or(Value::Null),
            json!(end_nanos),
            json!(if same_epoch {
                "partial_queue_unknown"
            } else {
                "unknown_cross_epoch"
            }),
            json!(task_id),
        ],
    )
    .await;
}

/// Finalize run-level timing at a terminal transition. Queue is
/// create->first-claim, execution is first-claim->terminal, total
/// is create->terminal, all same-epoch monotonic or NULL.
async fn finalize_run_timing_conn(
    st: &AppState,
    conn: &mut AnyConnection,
    run_id: &str,
) -> anyhow::Result<()> {
    let row = fetch_one_conn(
        st,
        conn,
        "SELECT process_epoch, monotonic_start_nanos, \
         monotonic_started_nanos FROM workflow_runs WHERE id = ?",
        &[json!(run_id)],
    )
    .await?;
    let Some(row) = row else { return Ok(()) };
    let end_nanos = monotonic_nanos();
    let same_epoch = row["process_epoch"].as_str() == Some(process_epoch());
    let parse = |v: &Value| -> Option<u128> { v.as_str().and_then(|s| s.parse().ok()) };
    let (queue_ms, execution_ms, total_ms) = if same_epoch {
        let start = parse(&row["monotonic_start_nanos"]);
        let started = parse(&row["monotonic_started_nanos"]);
        let end: u128 = end_nanos.parse().unwrap_or(0);
        let total = start
            .and_then(|s| end.checked_sub(s))
            .map(|ns| (ns / 1_000_000) as i64);
        let queue = match (start, started) {
            (Some(s), Some(t)) => t.checked_sub(s).map(|ns| (ns / 1_000_000) as i64),
            _ => None,
        };
        let execution = match (total, queue) {
            (Some(t), Some(q)) => Some((t - q).max(0)),
            _ => None,
        };
        (queue, execution, total)
    } else {
        (None, None, None)
    };
    // Approval/retry aggregates over executions: sum of known
    // values, NULL when any execution is unmeasured.
    let agg = fetch_conn(
        st,
        conn,
        "SELECT approval_wait_ms, retry_delay_ms FROM transition_executions \
         WHERE workflow_run_id = ?",
        &[json!(run_id)],
    )
    .await?;
    let sum_known = |key: &str| -> Option<i64> {
        if agg.is_empty() || agg.iter().any(|r| r[key].is_null()) {
            if agg.is_empty() {
                return Some(0);
            }
            return None;
        }
        Some(agg.iter().filter_map(|r| r[key].as_i64()).sum())
    };
    exec_conn(
        st,
        conn,
        "UPDATE workflow_runs SET queue_wait_ms = ?, \
         execution_elapsed_ms = ?, approval_wait_ms = ?, \
         retry_delay_ms = ?, total_elapsed_ms = ?, \
         monotonic_end_nanos = ?, \
         timing_provenance = 'server_measured', timing_quality = ? \
         WHERE id = ?",
        &[
            queue_ms.map(|v| json!(v)).unwrap_or(Value::Null),
            execution_ms.map(|v| json!(v)).unwrap_or(Value::Null),
            sum_known("approval_wait_ms")
                .map(|v| json!(v))
                .unwrap_or(Value::Null),
            sum_known("retry_delay_ms")
                .map(|v| json!(v))
                .unwrap_or(Value::Null),
            total_ms.map(|v| json!(v)).unwrap_or(Value::Null),
            json!(end_nanos),
            json!(if same_epoch {
                "measured"
            } else {
                "unknown_cross_epoch"
            }),
            json!(run_id),
        ],
    )
    .await?;
    Ok(())
}

/// Resolve the local ACP child pid for a task, when its session is
/// a local stdio subprocess. Remote agents: `None` (unknown).
async fn task_child_pid(st: &AppState, task_id: &str) -> Option<u32> {
    let row = fetch_one(
        &st.pool,
        "SELECT session_record_id FROM tasks WHERE id = ?",
        &[json!(task_id)],
    )
    .await
    .ok()
    .flatten()?;
    let session_id = row["session_record_id"].as_str()?;
    let handle = {
        let registry = st.acp.lock().await;
        registry.sessions.get(session_id).cloned()?
    };
    let pid = *handle.child_pid.lock().await;
    pid
}

/// Wave R4 sampler: server_process + host_system environment
/// samples plus child_pid_tree when the agent subprocess is
/// identifiable, at claim start, every configured interval, and
/// at handler end. Short tasks get start/end samples only.
fn spawn_resource_sampler(
    st: AppState,
    run_id: String,
    execution_id: String,
    task_id: String,
    agent_handler: bool,
) -> (
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();
    let handle = tokio::spawn(async move {
        let interval = Duration::from_millis(st.cfg.resource_sample_interval_ms.max(50));
        loop {
            let mut scopes = vec![
                raxor_execution::ResourceScope::ServerProcess,
                raxor_execution::ResourceScope::HostSystem,
            ];
            if agent_handler {
                if let Some(pid) = task_child_pid(&st, &task_id).await {
                    scopes.push(raxor_execution::ResourceScope::ChildPidTree { root_pid: pid });
                }
            }
            for scope in scopes {
                let mut sample = st.resource_monitor.sample_scope(scope);
                sample.task_id = Some(task_id.clone());
                sample.workflow_run_id = Some(run_id.clone());
                let _ = crate::telemetry::record_resource_sample(
                    &st.pool,
                    &sample,
                    Some(&execution_id),
                )
                .await;
            }
            tokio::select! {
                _ = &mut stop_rx => break,
                _ = tokio::time::sleep(interval) => {}
            }
        }
        // Final sample at handler end.
        let mut scopes = vec![
            raxor_execution::ResourceScope::ServerProcess,
            raxor_execution::ResourceScope::HostSystem,
        ];
        if agent_handler {
            if let Some(pid) = task_child_pid(&st, &task_id).await {
                scopes.push(raxor_execution::ResourceScope::ChildPidTree { root_pid: pid });
            }
        }
        for scope in scopes {
            let mut sample = st.resource_monitor.sample_scope(scope);
            sample.task_id = Some(task_id.clone());
            sample.workflow_run_id = Some(run_id.clone());
            let _ =
                crate::telemetry::record_resource_sample(&st.pool, &sample, Some(&execution_id))
                    .await;
        }
    });
    (stop_tx, handle)
}

pub(crate) fn gate(st: &AppState) -> Result<(), ApiError> {
    if st.cfg.workflows_enabled {
        Ok(())
    } else {
        Err(not_found("workflow"))
    }
}

pub(crate) fn owner(identity: &Option<Extension<AuthIdentity>>) -> Result<String, ApiError> {
    identity
        .as_ref()
        .map(|Extension(id)| id.key_id.clone())
        .filter(|k| !k.is_empty())
        .ok_or_else(|| err(StatusCode::UNAUTHORIZED, "authenticated identity required"))
}

pub(crate) fn typed_errors(errors: Vec<TemplateError>) -> ApiError {
    // ApiError carries a message string; embed the typed details as
    // JSON after a stable prefix the UI/tests can parse.
    let details = serde_json::to_string(&errors).unwrap_or_default();
    err(
        StatusCode::BAD_REQUEST,
        format!("validation failed: {details}"),
    )
}

/// Static Petri analysis publish gate (RSI R2,
/// docs/WORKFLOW-ANALYSIS.md): error-severity findings block
/// publish; warnings/info publish with the report. Returns the
/// report so publish responses can carry it.
pub(crate) async fn analysis_gate(
    st: &AppState,
    owner_id: &str,
    def: &TemplateDefinition,
) -> Result<raxor_workflow::analysis::AnalysisReport, ApiError> {
    let current = crate::handler_registry::current_registered(st, owner_id).await?;
    let report = raxor_workflow::analysis::analyze_template_with_handlers(def, &current);
    if report.summary.publishable {
        Ok(report)
    } else {
        let details = serde_json::to_string(&report.findings).unwrap_or_default();
        Err(err(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "static analysis failed: {} error finding(s) block publish: {details}",
                report.summary.errors
            ),
        ))
    }
}

/// Parse the optional `contracts` sidecar from an authoring body
/// (Wave 3). Absent/null = no contracts.
pub(crate) fn parse_contracts(
    body: &Value,
) -> Result<Vec<raxor_workflow::dsl::TransitionContract>, ApiError> {
    match body.get("contracts") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(v) => serde_json::from_value(v.clone()).map_err(|e| {
            err(
                StatusCode::BAD_REQUEST,
                format!("contracts do not match the typed schema: {e}"),
            )
        }),
    }
}

/// Wave 3 contract publish gate (RSI-PLAN §3.2/§5.3): effect
/// under-declaration vs the registered handler, root/place
/// discipline, and the tier-guard lint. Error findings block
/// publish (422, findings embedded); warnings ride the report.
pub(crate) async fn contract_gate(
    st: &AppState,
    owner_id: &str,
    def: &TemplateDefinition,
    contracts: &[raxor_workflow::dsl::TransitionContract],
) -> Result<Vec<raxor_workflow::contracts::ContractFinding>, ApiError> {
    let current = crate::handler_registry::current_registered(st, owner_id).await?;
    let findings = raxor_workflow::contracts::validate_contracts(def, contracts, &current);
    if findings.iter().any(|f| f.severity == "error") {
        let details = serde_json::to_string(&findings).unwrap_or_default();
        Err(err(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("contract check failed: error finding(s) block publish: {details}"),
        ))
    } else {
        Ok(findings)
    }
}

/// POST /api/v1/workflow-templates/analyze {definition} — static
/// Petri analysis of a draft definition (RSI R2). The definition
/// is deserialized, not structurally validated, so drafts with
/// schema issues still get findings; script handlers resolve
/// against the current registry.
pub async fn analyze_template(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let definition = body
        .get("definition")
        .ok_or_else(|| err(StatusCode::BAD_REQUEST, "definition is required"))?;
    if definition.to_string().len() > MAX_TEMPLATE_BYTES {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!("definition exceeds {MAX_TEMPLATE_BYTES} bytes"),
        ));
    }
    let def: TemplateDefinition = serde_json::from_value(definition.clone()).map_err(|e| {
        err(
            StatusCode::BAD_REQUEST,
            format!("definition does not match the typed schema: {e}"),
        )
    })?;
    let current = crate::handler_registry::current_registered(&st, &owner_id).await?;
    let report = raxor_workflow::analysis::analyze_template_with_handlers(&def, &current);
    Ok(Json(serde_json::to_value(report).unwrap_or_default()).into_response())
}

/// GET /api/v1/workflow-templates/{id}/analysis — analysis of the
/// latest published revision (latest revision when unpublished).
pub async fn template_analysis(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    owned_template(&st, &owner_id, &id).await?;
    let revision = fetch_one(
        &st.pool,
        "SELECT * FROM workflow_template_revisions \
         WHERE workflow_template_id = ? \
         ORDER BY (status = 'published') DESC, revision DESC LIMIT 1",
        &[json!(id)],
    )
    .await?
    .ok_or_else(|| not_found("workflow template revision"))?;
    let def: TemplateDefinition = serde_json::from_value(revision["definition_json"].clone())
        .map_err(|e| {
            err(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("stored definition does not parse: {e}"),
            )
        })?;
    let current = crate::handler_registry::current_registered(&st, &owner_id).await?;
    let report = raxor_workflow::analysis::analyze_template_with_handlers(&def, &current);
    let mut out = serde_json::to_value(report).unwrap_or_default();
    if let Some(obj) = out.as_object_mut() {
        obj.insert("template_id".into(), json!(id));
        obj.insert("revision_id".into(), revision["id"].clone());
        obj.insert("revision".into(), revision["revision"].clone());
        obj.insert("revision_status".into(), revision["status"].clone());
    }
    Ok(Json(out).into_response())
}

// ---------- transaction helpers ----------

pub(crate) async fn begin_txn(st: &AppState) -> anyhow::Result<AnyConnection> {
    let mut conn = st.pool.acquire().await?;
    let sql = if is_postgres(&st.pool) {
        "BEGIN"
    } else {
        "BEGIN IMMEDIATE"
    };
    // SQLite writers serialize; retry briefly on busy instead of
    // failing a claim that another worker is committing.
    for attempt in 0..50 {
        match sqlx::query(sql).execute(&mut *conn).await {
            Ok(_) => return Ok(conn),
            Err(e) if attempt < 49 && e.to_string().to_lowercase().contains("busy") => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(e) => return Err(e.into()),
        }
    }
    unreachable!()
}

/// Begin a transaction that serializes on the workflow-run row:
/// SQLite `BEGIN IMMEDIATE`, Postgres row lock `FOR UPDATE` (§7.2).
async fn begin_run_txn(st: &AppState, run_id: &str) -> anyhow::Result<AnyConnection> {
    let mut conn = begin_txn(st).await?;
    if is_postgres(&st.pool) {
        let _ = fetch_conn(
            st,
            &mut conn,
            "SELECT id FROM workflow_runs WHERE id = ? FOR UPDATE",
            &[json!(run_id)],
        )
        .await?;
    }
    Ok(conn)
}

pub(crate) async fn commit(conn: &mut AnyConnection) -> anyhow::Result<()> {
    sqlx::query("COMMIT").execute(&mut **conn).await?;
    Ok(())
}
pub(crate) async fn rollback(conn: &mut AnyConnection) {
    let _ = sqlx::query("ROLLBACK").execute(&mut **conn).await;
}

pub(crate) async fn exec_conn(
    st: &AppState,
    conn: &mut AnyConnection,
    sql: &str,
    binds: &[Value],
) -> anyhow::Result<u64> {
    let sql = translate_for(sql, is_postgres(&st.pool));
    let mut q = sqlx::query(&sql);
    for b in binds {
        q = bind_value(q, b);
    }
    Ok(q.execute(&mut **conn).await?.rows_affected())
}

pub(crate) async fn fetch_conn(
    st: &AppState,
    conn: &mut AnyConnection,
    sql: &str,
    binds: &[Value],
) -> anyhow::Result<Vec<Value>> {
    let sql = translate_for(sql, is_postgres(&st.pool));
    let mut q = sqlx::query(&sql);
    for b in binds {
        q = bind_value(q, b);
    }
    let rows = q.fetch_all(&mut **conn).await?;
    Ok(rows.iter().map(row_to_json).collect())
}

pub(crate) async fn fetch_one_conn(
    st: &AppState,
    conn: &mut AnyConnection,
    sql: &str,
    binds: &[Value],
) -> anyhow::Result<Option<Value>> {
    Ok(fetch_conn(st, conn, sql, binds).await?.into_iter().next())
}

/// Append an event inside the caller's run transaction, allocating
/// sequence by incrementing the run counter (never MAX(sequence)+1).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn append_event(
    st: &AppState,
    conn: &mut AnyConnection,
    run: &Value,
    kind: &str,
    payload: Value,
    actor_id: Option<&str>,
    transition_execution_id: Option<&str>,
    task_id: Option<&str>,
) -> anyhow::Result<i64> {
    let run_id = run["id"].as_str().unwrap_or_default();
    exec_conn(
        st,
        conn,
        "UPDATE workflow_runs SET event_sequence = event_sequence + 1 WHERE id = ?",
        &[json!(run_id)],
    )
    .await?;
    let row = fetch_one_conn(
        st,
        conn,
        "SELECT event_sequence FROM workflow_runs WHERE id = ?",
        &[json!(run_id)],
    )
    .await?
    .ok_or_else(|| anyhow::anyhow!("workflow run vanished"))?;
    let sequence = row["event_sequence"].as_i64().unwrap_or(0);
    exec_conn(
        st,
        conn,
        "INSERT INTO workflow_events (event_id, workflow_run_id, sequence, kind, \
         schema_version, payload_json, source, actor_id, correlation_id, \
         conversation_id, transition_execution_id, task_id, process_epoch, \
         monotonic_nanos, created_at) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        &[
            json!(new_id()),
            json!(run_id),
            json!(sequence),
            json!(kind),
            json!(EVENT_SCHEMA),
            json!(payload.to_string()),
            json!("workflow"),
            actor_id.map(|a| json!(a)).unwrap_or(Value::Null),
            json!(run_id),
            run["conversation_id"].clone(),
            transition_execution_id
                .map(|a| json!(a))
                .unwrap_or(Value::Null),
            task_id.map(|a| json!(a)).unwrap_or(Value::Null),
            json!(process_epoch()),
            json!(monotonic_nanos()),
            json!(now_rfc3339()),
        ],
    )
    .await?;
    Ok(sequence)
}

/// Pinned revision ∪ accepted expansion overlays (§7.2), inside the
/// caller's run transaction.
async fn load_union_def_conn(
    st: &AppState,
    conn: &mut AnyConnection,
    run: &Value,
) -> anyhow::Result<TemplateDefinition> {
    let revision = fetch_one_conn(
        st,
        conn,
        "SELECT * FROM workflow_template_revisions WHERE id = ?",
        &[run["workflow_template_revision_id"].clone()],
    )
    .await?
    .ok_or_else(|| anyhow::anyhow!("template revision vanished"))?;
    let pinned: TemplateDefinition = serde_json::from_value(revision["definition_json"].clone())?;
    let overlay_rows = fetch_conn(
        st,
        conn,
        "SELECT overlay_json FROM workflow_expansion_overlays \
         WHERE workflow_run_id = ? ORDER BY event_sequence, created_at",
        &[run["id"].clone()],
    )
    .await?;
    let overlay_values: Vec<Value> = overlay_rows
        .iter()
        .map(|o| o["overlay_json"].clone())
        .collect();
    Ok(merge_definition(&pinned, &overlay_values))
}

/// Append one event in its own run transaction (agent executor
/// anchors/gates observed outside the claim/complete transactions).
pub(crate) async fn append_event_standalone(
    st: &AppState,
    run_id: &str,
    kind: &str,
    payload: Value,
    transition_execution_id: Option<&str>,
    task_id: Option<&str>,
) -> anyhow::Result<i64> {
    let mut conn = begin_run_txn(st, run_id).await?;
    let result = async {
        let run = fetch_one_conn(
            st,
            &mut conn,
            "SELECT * FROM workflow_runs WHERE id = ?",
            &[json!(run_id)],
        )
        .await?
        .ok_or_else(|| anyhow::anyhow!("workflow run vanished"))?;
        append_event(
            st,
            &mut conn,
            &run,
            kind,
            payload,
            None,
            transition_execution_id,
            task_id,
        )
        .await
    }
    .await;
    match result {
        Ok(seq) => {
            commit(&mut conn).await?;
            Ok(seq)
        }
        Err(e) => {
            rollback(&mut conn).await;
            Err(e)
        }
    }
}

// ---------- templates ----------

/// Owner id of seeded example templates. System templates are
/// readable and launchable by every owner (the seeded
/// `latest-file-first-row` example must work for whoever holds the
/// bootstrap/admin key) but never mutable by them: revision
/// creation/publishing still require exact ownership.
pub const SYSTEM_OWNER: &str = "system";

pub(crate) async fn owned_template(
    st: &AppState,
    owner_id: &str,
    id: &str,
) -> Result<Value, ApiError> {
    fetch_one(
        &st.pool,
        "SELECT * FROM workflow_templates WHERE id = ? \
         AND (owner_id = ? OR owner_id = 'system')",
        &[json!(id), json!(owner_id)],
    )
    .await?
    .ok_or_else(|| not_found("workflow template"))
}

/// Exact-ownership check for template mutations (new revisions,
/// publishing into an existing template).
pub(crate) async fn owned_template_mutable(
    st: &AppState,
    owner_id: &str,
    id: &str,
) -> Result<Value, ApiError> {
    fetch_one(
        &st.pool,
        "SELECT * FROM workflow_templates WHERE id = ? AND owner_id = ?",
        &[json!(id), json!(owner_id)],
    )
    .await?
    .ok_or_else(|| not_found("workflow template"))
}

async fn template_view(st: &AppState, template: Value) -> Result<Value, ApiError> {
    let revisions = fetch_all(
        &st.pool,
        "SELECT * FROM workflow_template_revisions \
         WHERE workflow_template_id = ? ORDER BY revision",
        &[template["id"].clone()],
    )
    .await?;
    let latest_published = revisions
        .iter()
        .rev()
        .find(|r| r["status"] == "published")
        .cloned()
        .unwrap_or(Value::Null);
    let mut out = template;
    if let Some(obj) = out.as_object_mut() {
        obj.insert("type".into(), json!("executable"));
        obj.insert("revisions".into(), json!(revisions));
        obj.insert("latest_published_revision".into(), latest_published);
    }
    Ok(out)
}

/// Authoring parse: builtin + current script handlers, auto-pin
/// script transitions from the current registry, then strict
/// validation. Explicit stale pins are rejected by the lenient
/// parse (pin must match a current entry).
pub(crate) async fn parse_definition(
    st: &AppState,
    owner_id: &str,
    body: &Value,
) -> Result<TemplateDefinition, ApiError> {
    let definition = body
        .get("definition")
        .ok_or_else(|| err(StatusCode::BAD_REQUEST, "definition is required"))?;
    let current = crate::handler_registry::current_registered(st, owner_id).await?;
    let mut def = parse_template_with_handlers(definition, &current).map_err(typed_errors)?;
    crate::handler_registry::auto_pin(&mut def, &current)?;
    validate_template_with_handlers(&def, &current).map_err(typed_errors)?;
    Ok(def)
}

pub(crate) async fn insert_revision(
    st: &AppState,
    template_id: &str,
    owner_id: &str,
    def: &TemplateDefinition,
    publish: bool,
    provenance: &Value,
) -> Result<Value, ApiError> {
    insert_revision_with_contracts(
        st,
        template_id,
        owner_id,
        def,
        publish,
        provenance,
        &[],
        None,
    )
    .await
}

/// Wave 3: contracts (+ DSL source provenance) persist with the
/// revision sidecar (migration 0027).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn insert_revision_with_contracts(
    st: &AppState,
    template_id: &str,
    owner_id: &str,
    def: &TemplateDefinition,
    publish: bool,
    provenance: &Value,
    contracts: &[raxor_workflow::dsl::TransitionContract],
    dsl_source: Option<&str>,
) -> Result<Value, ApiError> {
    let mut conn = begin_txn(st).await?;
    let result = async {
        if is_postgres(&st.pool) {
            let _ = fetch_conn(
                st,
                &mut conn,
                "SELECT id FROM workflow_templates WHERE id = ? FOR UPDATE",
                &[json!(template_id)],
            )
            .await?;
        }
        let row = fetch_one_conn(
            st,
            &mut conn,
            "SELECT COALESCE(MAX(revision), 0) AS max_revision \
             FROM workflow_template_revisions WHERE workflow_template_id = ?",
            &[json!(template_id)],
        )
        .await?;
        let revision = row.and_then(|r| r["max_revision"].as_i64()).unwrap_or(0) + 1;
        let id = new_id();
        let now = now_rfc3339();
        exec_conn(
            st,
            &mut conn,
            "INSERT INTO workflow_template_revisions (id, workflow_template_id, \
             revision, schema_version, definition_json, content_hash, status, \
             provenance_json, created_by, created_at, published_at, \
             contracts_json, contracts_hash, dsl_source) \
             VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            &[
                json!(id),
                json!(template_id),
                json!(revision),
                json!(def.schema_version),
                json!(serde_json::to_string(def).unwrap_or_default()),
                json!(template_content_hash(def)),
                json!(if publish { "published" } else { "draft" }),
                json!(provenance.to_string()),
                json!(owner_id),
                json!(now.clone()),
                if publish { json!(now) } else { Value::Null },
                json!(serde_json::to_string(contracts).unwrap_or_else(|_| "[]".into())),
                json!(raxor_workflow::contracts::contracts_hash(contracts)),
                dsl_source.map(|d| json!(d)).unwrap_or(Value::Null),
            ],
        )
        .await?;
        exec_conn(
            st,
            &mut conn,
            "UPDATE workflow_templates SET updated_at = ? WHERE id = ?",
            &[json!(now_rfc3339()), json!(template_id)],
        )
        .await?;
        fetch_one_conn(
            st,
            &mut conn,
            "SELECT * FROM workflow_template_revisions WHERE id = ?",
            &[json!(id)],
        )
        .await
    }
    .await;
    match result {
        Ok(Some(row)) => {
            commit(&mut conn).await?;
            Ok(row)
        }
        Ok(None) => {
            rollback(&mut conn).await;
            Err(err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "revision insert failed",
            ))
        }
        Err(e) => {
            rollback(&mut conn).await;
            Err(e.into())
        }
    }
}

pub async fn list_handlers(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
) -> ApiResult {
    crate::handler_registry::list_workflow_handlers(State(st), identity).await
}

/// POST /api/v1/workflow-templates {name, description?, definition,
/// publish?} — JSON import; definition validated before any row.
pub async fn create_template(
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
    let def = parse_definition(&st, &owner_id, &body).await?;
    let contracts = parse_contracts(&body)?;
    let publish = body["publish"].as_bool().unwrap_or(false);
    // RSI R2 publish gate: analysis errors block before any row.
    // Wave 3: contract errors block publish the same way.
    let (analysis, contract_findings) = if publish {
        (
            Some(analysis_gate(&st, &owner_id, &def).await?),
            contract_gate(&st, &owner_id, &def, &contracts).await?,
        )
    } else {
        (None, Vec::new())
    };
    let id = new_id();
    let now = now_rfc3339();
    crate::db::execute(
        &st.pool,
        "INSERT INTO workflow_templates (id, owner_id, name, description, \
         created_at, updated_at) VALUES (?,?,?,?,?,?)",
        &[
            json!(id),
            json!(owner_id),
            json!(name),
            body.get("description").cloned().unwrap_or(Value::Null),
            json!(now.clone()),
            json!(now),
        ],
    )
    .await?;
    let provenance = body
        .get("provenance")
        .cloned()
        .unwrap_or_else(|| json!({"source": "json_import"}));
    let revision = insert_revision_with_contracts(
        &st,
        &id,
        &owner_id,
        &def,
        publish,
        &provenance,
        &contracts,
        None,
    )
    .await?;
    let template = owned_template(&st, &owner_id, &id).await?;
    let mut view = template_view(&st, template).await?;
    if let Some(obj) = view.as_object_mut() {
        obj.insert("revision".into(), revision);
        if let Some(report) = analysis {
            obj.insert(
                "analysis".into(),
                serde_json::to_value(report).unwrap_or_default(),
            );
        }
        if !contract_findings.is_empty() {
            obj.insert(
                "contract_findings".into(),
                serde_json::to_value(&contract_findings).unwrap_or_default(),
            );
        }
    }
    Ok((StatusCode::CREATED, Json(view)).into_response())
}

pub async fn list_templates(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    // Archived templates are hidden by default; `include_archived`
    // lets the UI offer unarchive (PATCH {archived: false}).
    let include_archived = matches!(
        q.get("include_archived").map(String::as_str),
        Some("true" | "1")
    );
    let rows = fetch_all(
        &st.pool,
        if include_archived {
            "SELECT * FROM workflow_templates \
             WHERE (owner_id = ? OR owner_id = 'system') \
             ORDER BY updated_at DESC LIMIT 500"
        } else {
            "SELECT * FROM workflow_templates \
             WHERE (owner_id = ? OR owner_id = 'system') \
             AND archived_at IS NULL ORDER BY updated_at DESC LIMIT 500"
        },
        &[json!(owner_id)],
    )
    .await?;
    let mut items = Vec::new();
    for row in rows {
        items.push(template_view(&st, row).await?);
    }
    Ok(Json(json!({ "items": items })).into_response())
}

pub async fn get_template(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let template = owned_template(&st, &owner_id, &id).await?;
    Ok(Json(template_view(&st, template).await?).into_response())
}

/// PATCH /api/v1/workflow-templates/{id} {name?, archived?} —
/// rename and/or archive/unarchive an owner template. This is the
/// escape hatch for duplicate names (`/r` ambiguity): rename one
/// copy, or archive it (archived templates leave the list and
/// `/r` resolution; unarchive with `{archived: false}`).
/// System templates are readable/launchable by everyone but never
/// mutable: mutating one is a 403 with guidance, not a silent
/// per-owner shadow row. Another owner's template is a 404 (no
/// existence leak), matching the other template endpoints.
/// Response: the full template view, same shape as GET.
pub async fn patch_template(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let Some(obj) = body.as_object() else {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "body must be a JSON object {name?, archived?}",
        ));
    };
    let name = match obj.get("name") {
        None => None,
        Some(v) => {
            let name = v.as_str().map(str::trim).unwrap_or("");
            if name.is_empty() || name.chars().count() > 200 {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    "name must be a non-empty string (max 200 chars)",
                ));
            }
            Some(name.to_string())
        }
    };
    let archived = match obj.get("archived") {
        None => None,
        Some(v) => Some(
            v.as_bool()
                .ok_or_else(|| err(StatusCode::BAD_REQUEST, "archived must be a boolean"))?,
        ),
    };
    if name.is_none() && archived.is_none() {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "nothing to update: provide name and/or archived",
        ));
    }
    // Owner-or-system lookup first so a system template gets the
    // human 403 below instead of the mutable-check 404.
    let template = owned_template(&st, &owner_id, &id).await?;
    if template["owner_id"].as_str() != Some(owner_id.as_str()) {
        return Err(err(
            StatusCode::FORBIDDEN,
            "system workflow templates cannot be renamed or archived; \
             publish your own copy and rename or archive that instead \
             (`/r` prefers your copy over the system template)",
        ));
    }
    let now = now_rfc3339();
    let new_name =
        name.unwrap_or_else(|| template["name"].as_str().unwrap_or_default().to_string());
    // Archiving an already-archived template keeps the original
    // archived_at (idempotent); unarchiving clears it.
    let new_archived_at = match archived {
        None => template["archived_at"].clone(),
        Some(true) if !template["archived_at"].is_null() => template["archived_at"].clone(),
        Some(true) => json!(now.clone()),
        Some(false) => Value::Null,
    };
    crate::db::execute(
        &st.pool,
        "UPDATE workflow_templates SET name = ?, archived_at = ?, \
         updated_at = ? WHERE id = ? AND owner_id = ?",
        &[
            json!(new_name),
            new_archived_at,
            json!(now),
            json!(id.clone()),
            json!(owner_id.clone()),
        ],
    )
    .await?;
    let template = owned_template(&st, &owner_id, &id).await?;
    Ok(Json(template_view(&st, template).await?).into_response())
}

/// POST /api/v1/workflow-templates/{id}/revisions {definition,
/// publish?} — editing creates a new revision; published revisions
/// are immutable.
pub async fn create_revision(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    owned_template_mutable(&st, &owner_id, &id).await?;
    let def = parse_definition(&st, &owner_id, &body).await?;
    let contracts = parse_contracts(&body)?;
    let publish = body["publish"].as_bool().unwrap_or(false);
    if publish {
        analysis_gate(&st, &owner_id, &def).await?;
        contract_gate(&st, &owner_id, &def, &contracts).await?;
    }
    let provenance = body
        .get("provenance")
        .cloned()
        .unwrap_or_else(|| json!({"source": "json_import"}));
    let revision = insert_revision_with_contracts(
        &st,
        &id,
        &owner_id,
        &def,
        publish,
        &provenance,
        &contracts,
        None,
    )
    .await?;
    Ok((StatusCode::CREATED, Json(revision)).into_response())
}

/// POST /api/v1/workflow-templates/{id}/revisions/{revision_id}/publish
pub async fn publish_revision(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path((id, revision_id)): Path<(String, String)>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    owned_template_mutable(&st, &owner_id, &id).await?;
    let revision = fetch_one(
        &st.pool,
        "SELECT * FROM workflow_template_revisions \
         WHERE id = ? AND workflow_template_id = ?",
        &[json!(revision_id), json!(id)],
    )
    .await?
    .ok_or_else(|| not_found("workflow template revision"))?;
    if revision["status"] == "published" {
        return Ok(Json(revision).into_response());
    }
    // Re-validate the exact stored definition before publishing
    // against builtin + current script handlers: a draft pinned to
    // a since-superseded registry commit is stale and must be
    // re-saved as a new revision (published revisions, by
    // contrast, keep running their pin).
    let current = crate::handler_registry::current_registered(&st, &owner_id).await?;
    let def = parse_template_with_handlers(&revision["definition_json"], &current)
        .map_err(typed_errors)?;
    validate_template_with_handlers(&def, &current).map_err(typed_errors)?;
    if template_content_hash(&def) != revision["content_hash"].as_str().unwrap_or("") {
        return Err(err(
            StatusCode::CONFLICT,
            "stored definition does not match its content hash",
        ));
    }
    // RSI R2 publish gate.
    analysis_gate(&st, &owner_id, &def).await?;
    // Wave 3: stored contracts re-checked against the current
    // registry (a handler whose effect class/permissions changed
    // since the draft was saved can newly under-declare).
    let contracts: Vec<raxor_workflow::dsl::TransitionContract> =
        serde_json::from_value(revision["contracts_json"].clone()).unwrap_or_default();
    contract_gate(&st, &owner_id, &def, &contracts).await?;
    crate::db::execute(
        &st.pool,
        "UPDATE workflow_template_revisions SET status = 'published', \
         published_at = ? WHERE id = ? AND status = 'draft'",
        &[json!(now_rfc3339()), json!(revision_id.clone())],
    )
    .await?;
    let row = fetch_one(
        &st.pool,
        "SELECT * FROM workflow_template_revisions WHERE id = ?",
        &[json!(revision_id)],
    )
    .await?
    .ok_or_else(|| not_found("workflow template revision"))?;
    Ok(Json(row).into_response())
}

// ---------- runs ----------

pub(crate) fn run_response(run: &Value) -> Value {
    json!({
        "id": run["id"],
        "workflow_run_id": run["id"],
        "type": "executable",
        "conversation_id": run["conversation_id"],
        "template_id": run["workflow_template_id"],
        "workflow_template_id": run["workflow_template_id"],
        "template_revision_id": run["workflow_template_revision_id"],
        "workflow_template_revision_id": run["workflow_template_revision_id"],
        "template_revision": run["template_revision"],
        "parent_run_id": run["parent_run_id"],
        "subworkflow_depth": run["subworkflow_depth"].as_i64().unwrap_or(0),
        "template_hash": run["template_hash"],
        "status": run["status"],
        // Wave B: 'live' | 'dry_run' (migration 0021). Older rows /
        // imported history default to live.
        "mode": run["mode"].as_str().unwrap_or("live"),
        "proposal_id": run["proposal_id"],
        "params": run["params_json"],
        "workspace_id": run["workspace_id"],
        "worktree_id": run["worktree_id"],
        "event_cursor": run["event_sequence"],
        "failure": run["failure_json"],
        "cancel_requested_at": run["cancel_requested_at"],
        "cancel_confirmed_at": run["cancel_confirmed_at"],
        "cancellation": {
            "state": if !run["cancel_confirmed_at"].is_null() {
                "confirmed"
            } else if !run["cancel_requested_at"].is_null() {
                "requested"
            } else {
                "none"
            },
            "requested_at": run["cancel_requested_at"],
            "confirmed_at": run["cancel_confirmed_at"],
        },
        "created_at": run["created_at"],
        "started_at": run["started_at"],
        "completed_at": run["completed_at"],
        "timing": {
            "queue_wait_ms": run["queue_wait_ms"],
            "execution_elapsed_ms": run["execution_elapsed_ms"],
            "approval_wait_ms": run["approval_wait_ms"],
            "retry_delay_ms": run["retry_delay_ms"],
            "total_elapsed_ms": run["total_elapsed_ms"],
            "process_epoch": run["process_epoch"],
            "provenance": run["timing_provenance"],
            "quality": run["timing_quality"],
        },
    })
}

pub(crate) async fn owned_run(st: &AppState, owner_id: &str, id: &str) -> Result<Value, ApiError> {
    fetch_one(
        &st.pool,
        "SELECT * FROM workflow_runs WHERE id = ? AND owner_id = ?",
        &[json!(id), json!(owner_id)],
    )
    .await?
    .ok_or_else(|| not_found("workflow run"))
}

/// POST /api/v1/workflow-runs — §8.1 idempotency exactly: hash the
/// canonical client request preserving whether `template_revision_id`
/// was omitted; check the idempotency record before resolving the
/// latest revision; same key+hash -> 200 existing, different -> 409,
/// unknown template/revision -> 404, unpublished revision -> 409.
pub async fn create_run(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let idempotency_key = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .ok_or_else(|| {
            err(
                StatusCode::BAD_REQUEST,
                "Idempotency-Key header is required",
            )
        })?;
    let (status, run) = create_run_inner(st, owner_id, idempotency_key, body).await?;
    Ok((status, Json(run)).into_response())
}

/// Shared run creation (§8.1 idempotency exactly as `create_run`):
/// profile launch and the AG-UI bridge resolve a profile to a
/// template/revision/params and call this, so every launch path
/// gets identical validation, admission preflight, and
/// idempotency. Body may additionally carry `prompt` (stored on
/// the WorkflowRunCreated event when the template does not declare
/// a `prompt` param) and `profile_id`/`profile_revision`
/// provenance; both are part of the canonical idempotency hash.
/// Returns (status, run_response).
pub(crate) async fn create_run_inner(
    st: AppState,
    owner_id: String,
    idempotency_key: String,
    body: Value,
) -> Result<(StatusCode, Value), ApiError> {
    gate(&st)?;
    // Validate/canonicalize request shape (not yet semantics).
    let obj = body
        .as_object()
        .ok_or_else(|| err(StatusCode::BAD_REQUEST, "request body must be an object"))?;
    let conversation_id = obj
        .get("conversation_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err(StatusCode::BAD_REQUEST, "conversation_id is required"))?
        .to_string();
    let template_id = obj
        .get("template_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err(StatusCode::BAD_REQUEST, "template_id is required"))?
        .to_string();
    let revision_present = obj.contains_key("template_revision_id");
    let revision_id = obj
        .get("template_revision_id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    if revision_present && obj["template_revision_id"] != Value::Null && revision_id.is_none() {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "template_revision_id must be a string",
        ));
    }
    let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));
    if !params.is_object() {
        return Err(err(StatusCode::BAD_REQUEST, "params must be an object"));
    }
    let mut workspace_id = obj
        .get("workspace_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    let mut worktree_id = obj
        .get("worktree_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    // Profile-launch provenance: prompt text + launching profile.
    // Stored on the WorkflowRunCreated event (and hashed), never
    // smuggled into params the template did not declare.
    let prompt = obj
        .get("prompt")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(8192).collect::<String>());
    let profile_id = obj
        .get("profile_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    let profile_revision = obj.get("profile_revision").cloned();
    let admission_override_reason = obj
        .get("admission_override_reason")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|r| !r.is_empty() && r.len() <= 1024)
        .map(str::to_string);
    // Canonical hash preserves omission of template_revision_id and
    // never includes a resolved "latest" revision.
    let mut canonical = Map::new();
    canonical.insert("conversation_id".into(), json!(conversation_id));
    canonical.insert("template_id".into(), json!(template_id));
    if revision_present {
        canonical.insert(
            "template_revision_id".into(),
            obj["template_revision_id"].clone(),
        );
    }
    canonical.insert("params".into(), params.clone());
    if let Some(w) = &workspace_id {
        canonical.insert("workspace_id".into(), json!(w));
    }
    if let Some(w) = &worktree_id {
        canonical.insert("worktree_id".into(), json!(w));
    }
    if let Some(r) = &admission_override_reason {
        canonical.insert("admission_override_reason".into(), json!(r));
    }
    if let Some(p) = &prompt {
        canonical.insert("prompt".into(), json!(p));
    }
    if let Some(p) = &profile_id {
        canonical.insert("profile_id".into(), json!(p));
    }
    if let Some(r) = &profile_revision {
        canonical.insert("profile_revision".into(), r.clone());
    }
    let request_hash = sha256_hex(canonical_json(&Value::Object(canonical)).as_bytes());

    // Idempotency check BEFORE resolving latest / validating params.
    if let Some(existing) = fetch_one(
        &st.pool,
        "SELECT * FROM command_idempotency WHERE actor_id = ? \
         AND command_kind = ? AND idempotency_key = ?",
        &[json!(owner_id), json!(COMMAND_KIND), json!(idempotency_key)],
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
        let run = owned_run(&st, &owner_id, run_id).await?;
        spawn_workflow_worker(st.clone(), run_id.to_string());
        return Ok((StatusCode::OK, run_response(&run)));
    }

    // Resolve template/revision, authorization, params, workspace —
    // all before creating anything.
    owned_template(&st, &owner_id, &template_id).await?;
    let conversation = fetch_one(
        &st.pool,
        "SELECT * FROM conversations WHERE id = ?",
        &[json!(conversation_id)],
    )
    .await?
    .ok_or_else(|| not_found("conversation"))?;
    if let Some(creator) = conversation["created_by_key_id"].as_str() {
        if creator != owner_id {
            return Err(not_found("conversation"));
        }
    }
    // Default the run's workspace/worktree binding from the
    // conversation when the caller did not name one: the binding
    // is the authorization grant for workspace file handlers, and
    // a chat-launched run must inherit the chat's workspace. The
    // canonical hash above preserves what the caller sent.
    if workspace_id.is_none() && worktree_id.is_none() {
        workspace_id = conversation["primary_workspace_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        worktree_id = conversation["primary_worktree_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
    }
    if let Some(ws) = &workspace_id {
        fetch_one(
            &st.pool,
            "SELECT id FROM workspaces WHERE id = ?",
            &[json!(ws)],
        )
        .await?
        .ok_or_else(|| not_found("workspace"))?;
    }
    if let Some(wt) = &worktree_id {
        fetch_one(
            &st.pool,
            "SELECT id FROM workspace_worktrees WHERE id = ?",
            &[json!(wt)],
        )
        .await?
        .ok_or_else(|| not_found("worktree"))?;
    }
    let revision = match &revision_id {
        Some(rid) => {
            let row = fetch_one(
                &st.pool,
                "SELECT * FROM workflow_template_revisions \
                 WHERE id = ? AND workflow_template_id = ?",
                &[json!(rid), json!(template_id)],
            )
            .await?
            .ok_or_else(|| not_found("workflow template revision"))?;
            if row["status"] != "published" {
                return Err(err(
                    StatusCode::CONFLICT,
                    "workflow template revision is not published",
                ));
            }
            row
        }
        None => fetch_one(
            &st.pool,
            "SELECT * FROM workflow_template_revisions \
             WHERE workflow_template_id = ? AND status = 'published' \
             ORDER BY revision DESC LIMIT 1",
            &[json!(template_id)],
        )
        .await?
        .ok_or_else(|| {
            err(
                StatusCode::CONFLICT,
                "workflow template has no published revision",
            )
        })?,
    };
    // Published revision: pins validate against all stored entries
    // (current + historical + archived), so later registry syncs
    // never change what this revision runs.
    let stored = crate::handler_registry::all_registered(&st, &owner_id).await?;
    let def = parse_template_with_handlers(&revision["definition_json"], &stored)
        .map_err(typed_errors)?;
    validate_template_with_handlers(&def, &stored).map_err(typed_errors)?;
    let normalized_params = validate_params(&def, &params).map_err(typed_errors)?;

    // Wave R5 run-level admission preflight: aggregate declared
    // resources (max request across transitions) against live
    // capacity/policy before creating anything. Reject and
    // require-user-decision (without an audited override reason)
    // return 409 with the persisted decision; queue/admit proceed
    // and the per-transition gate re-evaluates at execution.
    let mut preflight_decision_id: Option<String> = None;
    let mut preflight_override_applies = false;
    {
        let policy = crate::telemetry::admission_policy_for(&def, st.cfg.admission_allow_unknown);
        let mut aggregate = raxor_execution::admission::AdmissionRequest {
            task_class: format!("workflow:{template_id}"),
            ..Default::default()
        };
        for transition in &def.transitions {
            let req = crate::telemetry::admission_request_for(transition);
            aggregate.memory_request_bytes =
                [aggregate.memory_request_bytes, req.memory_request_bytes]
                    .into_iter()
                    .flatten()
                    .max();
            aggregate.memory_limit_bytes = [aggregate.memory_limit_bytes, req.memory_limit_bytes]
                .into_iter()
                .flatten()
                .max();
            aggregate.gpu_vram_request_bytes =
                [aggregate.gpu_vram_request_bytes, req.gpu_vram_request_bytes]
                    .into_iter()
                    .flatten()
                    .max();
            aggregate.gpu_vram_limit_bytes =
                [aggregate.gpu_vram_limit_bytes, req.gpu_vram_limit_bytes]
                    .into_iter()
                    .flatten()
                    .max();
            aggregate.concurrency_limit = [aggregate.concurrency_limit, req.concurrency_limit]
                .into_iter()
                .flatten()
                .min();
            aggregate.priority = aggregate.priority.max(req.priority);
            if aggregate.provider_id.is_none() {
                aggregate.provider_id = req.provider_id.clone();
            }
            if aggregate.model.is_none() {
                aggregate.model = req.model.clone();
            }
            if aggregate.cpu_class.is_none() {
                aggregate.cpu_class = req.cpu_class.clone();
            }
            // Most restrictive queue policy wins at run level.
            use raxor_execution::admission::QueuePolicy;
            aggregate.queue_policy = match (aggregate.queue_policy, req.queue_policy) {
                (QueuePolicy::Reject, _) | (_, QueuePolicy::Reject) => QueuePolicy::Reject,
                (QueuePolicy::RequireUserDecision, _) | (_, QueuePolicy::RequireUserDecision) => {
                    QueuePolicy::RequireUserDecision
                }
                _ => QueuePolicy::Queue,
            };
        }
        if aggregate.is_declared() || policy.is_declared() {
            let (decision_id, decision) = crate::telemetry::evaluate_admission(
                &st,
                Some(&owner_id),
                None,
                Some(&template_id),
                None,
                None,
                None,
                None,
                &aggregate,
                &policy,
            )
            .await?;
            use raxor_execution::admission::AdmissionOutcome;
            match decision.outcome {
                AdmissionOutcome::Reject => {
                    return Ok((
                        StatusCode::CONFLICT,
                        json!({
                            "error": "admission rejected",
                            "admission": {
                                "decision_id": decision_id,
                                "outcome": "reject",
                                "reasons": decision.reasons,
                                "overridable": decision.overridable,
                            },
                        }),
                    ));
                }
                AdmissionOutcome::RequireUserDecision if admission_override_reason.is_none() => {
                    return Ok((
                        StatusCode::CONFLICT,
                        json!({
                            "error": "admission requires a user decision;                                       resubmit with admission_override_reason to override",
                            "admission": {
                                "decision_id": decision_id,
                                "outcome": "require_user_decision",
                                "reasons": decision.reasons,
                                "overridable": decision.overridable,
                            },
                        }),
                    ));
                }
                outcome => {
                    preflight_override_applies = matches!(
                        outcome,
                        AdmissionOutcome::RequireUserDecision | AdmissionOutcome::Queue
                    );
                    preflight_decision_id = Some(decision_id);
                }
            }
        }
    }

    // Creation transaction: run row + initial tokens + created event
    // + idempotency record, atomically. Re-check idempotency inside
    // for concurrent same-key creates.
    let run_id = new_id();
    let now = now_rfc3339();
    let mut conn = begin_txn(&st).await?;
    let created = async {
        if let Some(existing) = fetch_one_conn(
            &st,
            &mut conn,
            "SELECT * FROM command_idempotency WHERE actor_id = ? \
             AND command_kind = ? AND idempotency_key = ?",
            &[json!(owner_id), json!(COMMAND_KIND), json!(idempotency_key)],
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
        exec_conn(
            &st,
            &mut conn,
            "INSERT INTO workflow_runs (id, owner_id, conversation_id, \
             workflow_template_id, workflow_template_revision_id, \
             template_revision, template_hash, status, params_json, \
             workspace_id, worktree_id, event_sequence, created_by, created_at, \
             process_epoch, monotonic_start_nanos, timing_provenance, \
             timing_quality) \
             VALUES (?,?,?,?,?,?,?,'queued',?,?,?,0,?,?,?,?,?,?)",
            &[
                json!(run_id),
                json!(owner_id),
                json!(conversation_id),
                json!(template_id),
                revision["id"].clone(),
                revision["revision"].clone(),
                revision["content_hash"].clone(),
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
        .ok_or_else(|| anyhow::anyhow!("run insert failed"))?;
        let sequence = append_event(
            &st,
            &mut conn,
            &run_row,
            "WorkflowRunCreated",
            json!({
                "status": "queued",
                "template_id": template_id,
                "template_revision_id": revision["id"],
                "template_revision": revision["revision"],
                "template_hash": revision["content_hash"],
                "profile_id": profile_id,
                "profile_revision": profile_revision,
                "prompt": prompt,
            }),
            Some(&owner_id),
            None,
            None,
        )
        .await?;
        for place in def.start_places() {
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
            "INSERT INTO command_idempotency (actor_id, command_kind, \
             idempotency_key, request_hash, workflow_run_id, created_at) \
             VALUES (?,?,?,?,?,?)",
            &[
                json!(owner_id),
                json!(COMMAND_KIND),
                json!(idempotency_key),
                json!(request_hash),
                json!(run_id),
                json!(now_rfc3339()),
            ],
        )
        .await?;
        Ok(None)
    }
    .await;
    match created {
        Ok(None) => {
            commit(&mut conn).await?;
            if let Some(decision_id) = &preflight_decision_id {
                let override_reason = if preflight_override_applies {
                    admission_override_reason.clone()
                } else {
                    None
                };
                let _ = crate::db::execute(
                    &st.pool,
                    "UPDATE admission_decisions SET workflow_run_id = ?, \
                     override_by = CASE WHEN ? IS NOT NULL THEN ? \
                       ELSE override_by END, \
                     override_at = CASE WHEN ? IS NOT NULL THEN ? \
                       ELSE override_at END, \
                     override_reason = COALESCE(?, override_reason) \
                     WHERE id = ?",
                    &[
                        json!(run_id),
                        override_reason
                            .clone()
                            .map(|r| json!(r))
                            .unwrap_or(Value::Null),
                        json!(owner_id),
                        override_reason
                            .clone()
                            .map(|r| json!(r))
                            .unwrap_or(Value::Null),
                        json!(now_rfc3339()),
                        override_reason
                            .clone()
                            .map(|r| json!(r))
                            .unwrap_or(Value::Null),
                        json!(decision_id),
                    ],
                )
                .await;
            }
            let run = owned_run(&st, &owner_id, &run_id).await?;
            if profile_id.is_none() {
                create_workflow_chat_projection(&st, &run).await;
            }
            spawn_workflow_worker(st.clone(), run_id);
            Ok((StatusCode::CREATED, run_response(&run)))
        }
        Ok(Some(existing_id)) => {
            rollback(&mut conn).await;
            // Lost a concurrent same-key race: same contract as replay.
            let existing = fetch_one(
                &st.pool,
                "SELECT * FROM command_idempotency WHERE actor_id = ? \
                 AND command_kind = ? AND idempotency_key = ?",
                &[json!(owner_id), json!(COMMAND_KIND), json!(idempotency_key)],
            )
            .await?;
            if existing.as_ref().and_then(|e| e["request_hash"].as_str())
                != Some(request_hash.as_str())
            {
                return Err(err(
                    StatusCode::CONFLICT,
                    "Idempotency-Key was already used with a different request",
                ));
            }
            let run = owned_run(&st, &owner_id, &existing_id).await?;
            Ok((StatusCode::OK, run_response(&run)))
        }
        Err(e) => {
            rollback(&mut conn).await;
            Err(e.into())
        }
    }
}

/// Launch a workflow profile: resolve executor/template/revision
/// policy from the profile row, map prompt text to `params.prompt`
/// when the template declares a string `prompt` param (otherwise
/// the prompt is stored on the WorkflowRunCreated event), and
/// create the run through the shared §8.1 path. Missing required
/// params fail 400 listing every `param_required` error before
/// anything is created. Shared by the REST endpoint and the
/// AG-UI bridge.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn launch_profile_workflow(
    st: AppState,
    owner_id: String,
    profile: &Value,
    conversation_id: &str,
    workspace_id: Option<String>,
    worktree_id: Option<String>,
    mut params: Value,
    prompt: Option<String>,
    idempotency_key: String,
) -> Result<(StatusCode, Value), ApiError> {
    gate(&st)?;
    let profile_id = profile["id"].as_str().unwrap_or_default().to_string();
    if profile["executor_kind"].as_str().unwrap_or("acp") != "workflow" {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!(
                "profile {profile_id} is not a workflow profile \
                 (executor_kind={})",
                profile["executor_kind"].as_str().unwrap_or("acp")
            ),
        ));
    }
    let template_id = profile["workflow_template_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            err(
                StatusCode::BAD_REQUEST,
                format!("workflow profile {profile_id} has no workflow_template_id"),
            )
        })?
        .to_string();
    let policy = profile["workflow_revision_policy"]
        .as_str()
        .unwrap_or("latest");
    let pinned_revision_id = match policy {
        "latest" => None,
        "pinned" => Some(
            profile["workflow_template_revision_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    err(
                        StatusCode::BAD_REQUEST,
                        format!(
                            "workflow profile {profile_id} is pinned but has no \
                             workflow_template_revision_id"
                        ),
                    )
                })?
                .to_string(),
        ),
        other => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!("workflow_revision_policy must be latest|pinned, got {other}"),
            ));
        }
    };
    if !params.is_object() {
        return Err(err(StatusCode::BAD_REQUEST, "params must be an object"));
    }
    // Prompt mapping needs the resolved definition; when no
    // published revision exists, create_run_inner reports that
    // (409) and no mapping is attempted.
    let mut prompt_mapped_to_param = false;
    if let Some(prompt_text) = prompt.as_deref().filter(|s| !s.is_empty()) {
        let revision = match &pinned_revision_id {
            Some(rid) => {
                fetch_one(
                    &st.pool,
                    "SELECT * FROM workflow_template_revisions \
                 WHERE id = ? AND workflow_template_id = ?",
                    &[json!(rid), json!(template_id)],
                )
                .await?
            }
            None => {
                fetch_one(
                    &st.pool,
                    "SELECT * FROM workflow_template_revisions \
                 WHERE workflow_template_id = ? AND status = 'published' \
                 ORDER BY revision DESC LIMIT 1",
                    &[json!(template_id)],
                )
                .await?
            }
        };
        if let Some(revision) = revision {
            if let Ok(def) =
                serde_json::from_value::<TemplateDefinition>(revision["definition_json"].clone())
            {
                let declares_prompt = def
                    .params
                    .iter()
                    .any(|p| p.name == "prompt" && p.param_type == ParamType::String);
                if declares_prompt && params.get("prompt").is_none() {
                    params
                        .as_object_mut()
                        .unwrap()
                        .insert("prompt".into(), json!(prompt_text));
                    prompt_mapped_to_param = true;
                }
            }
        }
    }
    let mut body = json!({
        "conversation_id": conversation_id,
        "template_id": template_id,
        "params": params,
        "profile_id": profile_id,
        "profile_revision": profile["revision"],
    });
    if let Some(rid) = &pinned_revision_id {
        body["template_revision_id"] = json!(rid);
    }
    if let Some(ws) = &workspace_id {
        body["workspace_id"] = json!(ws);
    }
    if let Some(wt) = &worktree_id {
        body["worktree_id"] = json!(wt);
    }
    if let Some(p) = prompt.as_deref().filter(|s| !s.is_empty()) {
        body["prompt"] = json!(p);
    }
    let (status, mut run) = create_run_inner(st, owner_id, idempotency_key, body).await?;
    if let Some(obj) = run.as_object_mut() {
        obj.insert("profile_id".into(), json!(profile_id));
        obj.insert("profile_revision".into(), profile["revision"].clone());
        obj.insert("executor_kind".into(), json!("workflow"));
        obj.insert(
            "prompt".into(),
            prompt.map(|p| json!(p)).unwrap_or(Value::Null),
        );
        obj.insert(
            "prompt_mapped_to_param".into(),
            json!(prompt_mapped_to_param),
        );
    }
    Ok((status, run))
}

/// POST /api/v1/profiles/{id}/run-workflow
/// {conversation_id, workspace_id?, worktree_id?, params?, prompt?}
/// — launch the profile's workflow template (latest or pinned
/// revision per profile policy). `Idempotency-Key` header is
/// passed through when sent (same §8.1 contract as
/// POST /workflow-runs); when absent a fresh key is generated, so
/// retries without a key create a new run. Workspace/worktree
/// default from the conversation binding. Returns the workflow
/// run (201 created / 200 idempotent replay).
pub async fn run_profile_workflow(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let profile = fetch_one(
        &st.pool,
        "SELECT * FROM profiles WHERE id = ? ORDER BY revision DESC LIMIT 1",
        &[json!(id)],
    )
    .await?
    .ok_or_else(|| not_found("profile"))?;
    let conversation_id = body["conversation_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err(StatusCode::BAD_REQUEST, "conversation_id is required"))?
        .to_string();
    let params = body.get("params").cloned().unwrap_or_else(|| json!({}));
    let prompt = body["prompt"].as_str().map(|s| s.to_string());
    let workspace_id = body["workspace_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    let worktree_id = body["worktree_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    let idempotency_key = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .unwrap_or_else(new_id);
    let (status, run) = launch_profile_workflow(
        st,
        owner_id,
        &profile,
        &conversation_id,
        workspace_id,
        worktree_id,
        params,
        prompt,
        idempotency_key,
    )
    .await?;
    Ok((status, Json(run)).into_response())
}

pub async fn list_runs(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let rows = if let Some(cid) = q.get("conversation_id") {
        fetch_all(
            &st.pool,
            "SELECT * FROM workflow_runs WHERE owner_id = ? \
             AND conversation_id = ? ORDER BY created_at DESC LIMIT 200",
            &[json!(owner_id), json!(cid)],
        )
        .await?
    } else {
        fetch_all(
            &st.pool,
            "SELECT * FROM workflow_runs WHERE owner_id = ? \
             ORDER BY created_at DESC LIMIT 200",
            &[json!(owner_id)],
        )
        .await?
    };
    let items: Vec<Value> = rows.iter().map(run_response).collect();
    Ok(Json(json!({ "items": items })).into_response())
}

/// Wave R4 snapshot timing: overlap-aware rollup over execution
/// intervals (monotonic offsets, same epoch only) with critical
/// path dependencies inferred from the template graph — labelled
/// estimated, per §11.1. Queue/approval/retry are run aggregates.
fn timing_summary_json(run: &Value, executions: &[Value], definition: &Value) -> Value {
    use raxor_execution::timing::{rollup, IntervalKind, TimingInterval};
    let epoch = run["process_epoch"].as_str();
    let starts: Vec<Option<u64>> = executions
        .iter()
        .map(|e| {
            if e["process_epoch"].as_str() == epoch && epoch.is_some() {
                e["monotonic_start_nanos"]
                    .as_str()
                    .and_then(|v| v.parse::<u128>().ok())
                    .map(|ns| (ns / 1_000_000) as u64)
            } else {
                None
            }
        })
        .collect();
    let origin = starts.iter().filter_map(|s| *s).min().unwrap_or(0);
    // transition_key -> producing transition keys (via places)
    let mut producers: HashMap<String, Vec<String>> = HashMap::new();
    if let (Some(arcs), Some(transitions)) = (
        definition["arcs"].as_array(),
        definition["transitions"].as_array(),
    ) {
        let transition_keys: HashSet<&str> = transitions
            .iter()
            .filter_map(|t| t["key"].as_str())
            .collect();
        for arc in arcs {
            let (from, to) = (
                arc["from"].as_str().unwrap_or(""),
                arc["to"].as_str().unwrap_or(""),
            );
            if transition_keys.contains(from) {
                // transition -> place: record place producer
                producers
                    .entry(format!("place:{to}"))
                    .or_default()
                    .push(from.to_string());
            } else if transition_keys.contains(to) {
                producers
                    .entry(to.to_string())
                    .or_default()
                    .push(format!("place:{from}"));
            }
        }
    }
    let mut intervals: Vec<TimingInterval> = Vec::new();
    for (execution, start) in executions.iter().zip(starts.iter()) {
        let id = execution["id"].as_str().unwrap_or("").to_string();
        let elapsed = execution["execution_elapsed_ms"].as_i64();
        let mut interval = match (start, elapsed) {
            (Some(start), Some(elapsed)) if elapsed >= 0 => TimingInterval::new(
                id.clone(),
                IntervalKind::Execution,
                start.saturating_sub(origin),
                start.saturating_sub(origin) + elapsed as u64,
            ),
            _ => TimingInterval::unknown(id.clone(), IntervalKind::Execution),
        };
        // Dependencies: executions of transitions producing this
        // transition's input places, completed before it started.
        let transition_key = execution["transition_key"].as_str().unwrap_or("");
        let mut deps = Vec::new();
        if let Some(places) = producers.get(transition_key) {
            for place in places {
                if let Some(producer_keys) = producers.get(place) {
                    for producer_key in producer_keys {
                        for other in executions {
                            if other["transition_key"].as_str() == Some(producer_key.as_str())
                                && other["id"].as_str() != Some(id.as_str())
                                && other["status"] == "completed"
                            {
                                if let Some(other_id) = other["id"].as_str() {
                                    if !deps.contains(&other_id.to_string()) {
                                        deps.push(other_id.to_string());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        interval.depends_on = deps;
        intervals.push(interval);
    }
    let wall = run["total_elapsed_ms"]
        .as_i64()
        .filter(|v| *v >= 0)
        .map(|v| v as u64);
    let rolled = rollup(&intervals, wall, false);
    json!({
        "wall_ms": rolled.wall_ms,
        "active_execution_ms": rolled.active_execution_ms,
        "total_work_ms": rolled.total_work_ms,
        "queue_wait_ms": run["queue_wait_ms"],
        "approval_wait_ms": run["approval_wait_ms"],
        "retry_delay_ms": run["retry_delay_ms"],
        "critical_path_ms": rolled.critical_path_ms,
        "critical_path_ids": rolled.critical_path_ids,
        "critical_path_estimated": rolled.critical_path_estimated,
        "unknown_intervals": rolled.unknown_intervals,
        "provenance": run["timing_provenance"],
        "quality": run["timing_quality"],
        "process_epoch": run["process_epoch"],
    })
}

async fn run_snapshot(st: &AppState, run: &Value) -> Result<Value, ApiError> {
    // One read transaction: gate/task/run statuses must be a
    // consistent snapshot, not interleaved with the worker's writes.
    let mut conn = begin_txn(st).await?;
    if is_postgres(&st.pool) {
        let _ = sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
            .execute(&mut *conn)
            .await;
    }
    let result = run_snapshot_txn(st, &mut conn, run).await;
    rollback(&mut conn).await;
    result
}

async fn run_snapshot_txn(
    st: &AppState,
    conn: &mut AnyConnection,
    run: &Value,
) -> Result<Value, ApiError> {
    let run_id = run["id"].clone();
    // Re-read the run row inside the transaction.
    let run_owned;
    let run = match fetch_one_conn(
        st,
        conn,
        "SELECT * FROM workflow_runs WHERE id = ?",
        std::slice::from_ref(&run_id),
    )
    .await?
    {
        Some(fresh) => {
            run_owned = fresh;
            &run_owned
        }
        None => run,
    };
    let revision = fetch_one_conn(
        st,
        conn,
        "SELECT * FROM workflow_template_revisions WHERE id = ?",
        &[run["workflow_template_revision_id"].clone()],
    )
    .await?;
    let tokens = fetch_conn(
        st,
        conn,
        "SELECT * FROM workflow_tokens WHERE workflow_run_id = ? \
         ORDER BY created_at, token_key",
        std::slice::from_ref(&run_id),
    )
    .await?;
    let executions = fetch_conn(
        st,
        conn,
        "SELECT * FROM transition_executions WHERE workflow_run_id = ? \
         ORDER BY created_at, transition_key, attempt",
        std::slice::from_ref(&run_id),
    )
    .await?;
    let tasks = fetch_conn(
        st,
        conn,
        "SELECT * FROM tasks WHERE workflow_run_id = ? ORDER BY created_at",
        std::slice::from_ref(&run_id),
    )
    .await?;
    // Pilot anchors (§15.9): every record cross-links back to the
    // workflow run / transition execution / child task, so reload and
    // restart render the same graph without duplicating execution.
    let overlays = fetch_conn(
        st,
        conn,
        "SELECT * FROM workflow_expansion_overlays WHERE workflow_run_id = ? \
         ORDER BY event_sequence, created_at",
        std::slice::from_ref(&run_id),
    )
    .await?;
    let tool_calls = fetch_conn(
        st,
        conn,
        "SELECT * FROM tool_calls WHERE workflow_run_id = ? ORDER BY created_at",
        std::slice::from_ref(&run_id),
    )
    .await?;
    let approvals = fetch_conn(
        st,
        conn,
        "SELECT * FROM approvals WHERE workflow_run_id = ? ORDER BY created_at",
        std::slice::from_ref(&run_id),
    )
    .await?;
    let elicitations = fetch_conn(
        st,
        conn,
        "SELECT * FROM elicitations WHERE workflow_run_id = ? ORDER BY created_at",
        std::slice::from_ref(&run_id),
    )
    .await?;
    let artifacts = fetch_conn(
        st,
        conn,
        "SELECT * FROM artifacts WHERE workflow_run_id = ? \
         AND deleted_at IS NULL ORDER BY created_at",
        std::slice::from_ref(&run_id),
    )
    .await?;
    let provider_runs = fetch_conn(
        st,
        conn,
        "SELECT * FROM runs WHERE workflow_run_id = ? ORDER BY created_at",
        std::slice::from_ref(&run_id),
    )
    .await?;
    // Wave R3: normalized usage for this run (delta sums + latest
    // snapshot, never snapshot-summed) with per-task reconciliation.
    let usage_rows = fetch_conn(
        st,
        conn,
        "SELECT * FROM usage_records WHERE workflow_run_id = ? \
         ORDER BY timestamp_ms, request_order, id",
        std::slice::from_ref(&run_id),
    )
    .await?;
    let usage_records: Vec<raxor_execution::UsageRecord> = usage_rows
        .iter()
        .map(crate::telemetry::row_to_usage_record)
        .collect();
    // Wave R4: resource samples/rollups for this run.
    let resource_samples = fetch_conn(
        st,
        conn,
        "SELECT * FROM resource_samples WHERE workflow_run_id = ? \
         ORDER BY sampled_at_ms, id",
        std::slice::from_ref(&run_id),
    )
    .await?;
    let resource_rollups = fetch_conn(
        st,
        conn,
        "SELECT * FROM resource_rollups WHERE workflow_run_id = ? \
         ORDER BY bucket_start_ms, metric",
        std::slice::from_ref(&run_id),
    )
    .await?;
    // Wave R5: admission decisions with persisted inputs + audit.
    let admission_decisions = fetch_conn(
        st,
        conn,
        "SELECT * FROM admission_decisions WHERE workflow_run_id = ? \
         ORDER BY created_at, id",
        std::slice::from_ref(&run_id),
    )
    .await?;
    // Definition shown is pinned revision ∪ accepted overlays (§7.2);
    // the pinned revision itself is returned separately, unmutated.
    let pinned = revision
        .as_ref()
        .map(|r| r["definition_json"].clone())
        .unwrap_or(Value::Null);
    let union = serde_json::from_value::<TemplateDefinition>(pinned.clone())
        .map(|def| {
            let overlay_values: Vec<Value> =
                overlays.iter().map(|o| o["overlay_json"].clone()).collect();
            serde_json::to_value(merge_definition(&def, &overlay_values))
                .unwrap_or_else(|_| pinned.clone())
        })
        .unwrap_or_else(|_| pinned.clone());
    let pending_gates: Vec<Value> = approvals
        .iter()
        .filter(|a| a["status"] == "pending")
        .map(|a| {
            json!({"kind": "approval", "id": a["id"],
            "task_id": a["task_id"],
            "transition_execution_id": a["transition_execution_id"],
            "capability": a["capability"], "tool_call_id": a["tool_call_id"]})
        })
        .chain(
            elicitations
                .iter()
                .filter(|e| e["status"] == "pending")
                .map(|e| {
                    json!({"kind": "elicitation", "id": e["id"],
                    "task_id": e["task_id"],
                    "transition_execution_id": e["transition_execution_id"],
                    "message": e["message"]})
                }),
        )
        .collect();
    let mut pending_gates = pending_gates;
    for decision in &admission_decisions {
        // Only surface the admission gate once the attempt has
        // actually parked (execution waiting_gate): the decision row
        // is persisted before the park status updates, so without
        // this a snapshot can show a pending gate on a still-running
        // run. Approval/elicitation gates set statuses before
        // inserting their row; admission cannot (outcome unknown
        // until evaluated), so gate visibility is tied to the park.
        let parked = executions.iter().any(|e| {
            e["id"] == decision["transition_execution_id"] && e["status"] == "waiting_gate"
        });
        if parked
            && decision["outcome"] == "require_user_decision"
            && decision["override_by"].is_null()
        {
            pending_gates.push(json!({
                "kind": "admission",
                "id": decision["id"],
                "task_id": decision["task_id"],
                "transition_execution_id": decision["transition_execution_id"],
                "transition_key": decision["transition_key"],
                "reasons": decision["reasons_json"],
                "overridable": decision["overridable"],
            }));
        }
    }
    let mut out = run_response(run);
    if let Some(obj) = out.as_object_mut() {
        obj.insert("definition".into(), union.clone());
        obj.insert("pinned_definition".into(), pinned);
        obj.insert("tokens".into(), json!(tokens));
        obj.insert("transition_executions".into(), json!(executions));
        obj.insert("tasks".into(), json!(tasks));
        obj.insert("expansion_overlays".into(), json!(overlays));
        obj.insert("tool_calls".into(), json!(tool_calls));
        obj.insert("approvals".into(), json!(approvals));
        obj.insert("elicitations".into(), json!(elicitations));
        obj.insert("artifacts".into(), json!(artifacts));
        obj.insert("provider_runs".into(), json!(provider_runs));
        obj.insert("pending_gates".into(), json!(pending_gates));
        obj.insert(
            "usage".into(),
            crate::telemetry::usage_summary_json(&usage_records),
        );
        obj.insert(
            "usage_records".into(),
            serde_json::to_value(&usage_records).unwrap_or(json!([])),
        );
        obj.insert(
            "timing".into(),
            timing_summary_json(run, &executions, &union),
        );
        obj.insert(
            "resources".into(),
            crate::telemetry::resource_summary_json(&resource_samples, &resource_rollups),
        );
        obj.insert("resource_samples".into(), json!(resource_samples));
        obj.insert("resource_rollups".into(), json!(resource_rollups));
        obj.insert("admission_decisions".into(), json!(admission_decisions));
        // Wave B: dry-run record (pinned input, sandbox, per-
        // transition mock flags, diff, result) or null for live runs.
        obj.insert(
            "dry_run".into(),
            crate::dry_run::dry_view_for_run(st, run_id.as_str().unwrap_or_default())
                .await
                .unwrap_or(Value::Null),
        );
    }
    // R2 (§15.15): navigation anchors projected from the
    // normalized records above — task/tool/transition/gate/
    // artifact cross-links, no duplicated execution state.
    let anchors = raxor_agent::anchors_from_snapshot(&out);
    if let Some(obj) = out.as_object_mut() {
        obj.insert(
            "anchors".into(),
            serde_json::to_value(anchors).unwrap_or(json!([])),
        );
    }
    Ok(out)
}

pub async fn get_run(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let run = owned_run(&st, &owner_id, &id).await?;
    Ok(Json(run_snapshot(&st, &run).await?).into_response())
}

/// GET /api/v1/workflow-runs/{id}/events?after=<sequence> — SSE with
/// a stable sequence cursor; invalid cursor gets a snapshot first.
pub async fn run_events_sse(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let run = owned_run(&st, &owner_id, &id).await?;
    let current = run["event_sequence"].as_i64().unwrap_or(0);
    let after_raw = q.get("after").cloned();
    let after_parsed: Option<i64> = after_raw.as_deref().and_then(|s| s.parse().ok());
    let (cursor, snapshot_first) = match after_parsed {
        Some(n) if n >= 0 && n <= current => (n, false),
        _ if after_raw.is_none() => (0, false),
        _ => (current, true),
    };
    let snapshot = if snapshot_first {
        Some(run_snapshot(&st, &run).await?)
    } else {
        None
    };
    let state = (st, owner_id, id, snapshot, cursor);
    let stream = futures_util::stream::unfold(
        state,
        move |(st, owner_id, id, snapshot, mut cursor)| async move {
            if let Some(snap) = snapshot {
                let event = Event::default()
                    .event("snapshot")
                    .id(cursor.to_string())
                    .data(snap.to_string());
                return Some((
                    Ok::<Event, Infallible>(event),
                    (st, owner_id, id, None, cursor),
                ));
            }
            loop {
                let rows = fetch_all(
                    &st.pool,
                    "SELECT * FROM workflow_events WHERE workflow_run_id = ? \
                 AND sequence > ? ORDER BY sequence LIMIT 100",
                    &[json!(id), json!(cursor)],
                )
                .await
                .unwrap_or_default();
                if let Some(row) = rows.into_iter().next() {
                    cursor = row["sequence"].as_i64().unwrap_or(cursor);
                    let kind = row["kind"].as_str().unwrap_or("event").to_string();
                    let data = json!({
                        "eventId": row["event_id"],
                        "schemaVersion": row["schema_version"],
                        "conversationId": row["conversation_id"],
                        "workflowRunId": row["workflow_run_id"],
                        "transitionExecutionId": row["transition_execution_id"],
                        "taskId": row["task_id"],
                        "sequence": row["sequence"],
                        "kind": row["kind"],
                        "source": row["source"],
                        "actorId": row["actor_id"],
                        "correlationId": row["correlation_id"],
                        "recordedAt": row["created_at"],
                        "processEpoch": row["process_epoch"],
                        "monotonicNanos": row["monotonic_nanos"],
                        "payload": row["payload_json"],
                    });
                    let event = Event::default()
                        .event(kind)
                        .id(cursor.to_string())
                        .data(data.to_string());
                    return Some((Ok(event), (st, owner_id, id, None, cursor)));
                }
                // Terminal and fully drained: close the stream.
                if let Ok(run) = owned_run(&st, &owner_id, &id).await {
                    let status = run["status"].as_str().unwrap_or("");
                    if matches!(status, "completed" | "failed" | "cancelled")
                        && cursor >= run["event_sequence"].as_i64().unwrap_or(0)
                    {
                        return None;
                    }
                } else {
                    return None;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        },
    );
    Ok(Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response())
}

/// POST /api/v1/workflow-runs/{id}/cancel — durable cancel request;
/// the worker finalizes (in-flight deterministic work is observed,
/// not assumed stopped).
pub async fn cancel_run(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let run = owned_run(&st, &owner_id, &id).await?;
    let status = run["status"].as_str().unwrap_or("");
    if matches!(
        status,
        "completed" | "failed" | "cancelled" | "cancel_requested"
    ) {
        return Ok(Json(run_response(&run)).into_response());
    }
    let mut conn = begin_run_txn(&st, &id).await?;
    let result = async {
        let fresh = fetch_one_conn(
            &st,
            &mut conn,
            "SELECT * FROM workflow_runs WHERE id = ?",
            &[json!(id)],
        )
        .await?
        .ok_or_else(|| anyhow::anyhow!("run vanished"))?;
        let fresh_status = fresh["status"].as_str().unwrap_or("").to_string();
        if matches!(
            fresh_status.as_str(),
            "completed" | "failed" | "cancelled" | "cancel_requested"
        ) {
            return Ok::<(Value, Vec<String>), anyhow::Error>((fresh, Vec::new()));
        }
        exec_conn(
            &st,
            &mut conn,
            "UPDATE workflow_runs SET status = 'cancel_requested', \
             cancel_requested_at = COALESCE(cancel_requested_at, ?) WHERE id = ?",
            &[json!(now_rfc3339()), json!(id)],
        )
        .await?;
        // Wave 4: propagate to sub-workflow child runs.
        exec_conn(
            &st,
            &mut conn,
            "UPDATE workflow_runs SET status = 'cancel_requested', \
             cancel_requested_at = COALESCE(cancel_requested_at, ?) \
             WHERE parent_run_id = ? AND status NOT IN \
             ('completed','failed','cancelled','cancel_requested')",
            &[json!(now_rfc3339()), json!(id)],
        )
        .await?;
        // Durable propagation to active children (§15.12): child
        // tasks, provider runs and tool calls record the request now;
        // confirmation waits until executors actually terminate.
        let child_tasks = fetch_conn(
            &st,
            &mut conn,
            "SELECT id, run_id FROM tasks WHERE workflow_run_id = ? \
             AND status IN ('queued', 'running', 'waiting_gate')",
            &[json!(id)],
        )
        .await?;
        exec_conn(
            &st,
            &mut conn,
            "UPDATE tasks SET status = 'cancel_requested' \
             WHERE workflow_run_id = ? \
             AND status IN ('queued', 'running', 'waiting_gate')",
            &[json!(id)],
        )
        .await?;
        exec_conn(
            &st,
            &mut conn,
            "UPDATE runs SET status = 'cancel_requested' \
             WHERE workflow_run_id = ? \
             AND status IN ('queued', 'running', 'waiting_gate')",
            &[json!(id)],
        )
        .await?;
        exec_conn(
            &st,
            &mut conn,
            "UPDATE tool_calls SET status = 'cancel_requested' \
             WHERE workflow_run_id = ? \
             AND status IN ('queued', 'pending', 'in_progress', 'running')",
            &[json!(id)],
        )
        .await?;
        append_event(
            &st,
            &mut conn,
            &fresh,
            "WorkflowRunCancelRequested",
            json!({
                "status": "cancel_requested",
                "cancellation": "requested",
                "child_task_ids": child_tasks.iter()
                    .map(|t| t["id"].clone()).collect::<Vec<_>>(),
                "provider_run_ids": child_tasks.iter()
                    .map(|t| t["run_id"].clone()).collect::<Vec<_>>(),
            }),
            Some(&owner_id),
            None,
            None,
        )
        .await?;
        let row = fetch_one_conn(
            &st,
            &mut conn,
            "SELECT * FROM workflow_runs WHERE id = ?",
            &[json!(id)],
        )
        .await?
        .ok_or_else(|| anyhow::anyhow!("run vanished"))?;
        let child_ids: Vec<String> = child_tasks
            .iter()
            .filter_map(|t| t["id"].as_str().map(|s| s.to_string()))
            .collect();
        Ok::<(Value, Vec<String>), anyhow::Error>((row, child_ids))
    }
    .await;
    match result {
        Ok((row, child_ids)) => {
            commit(&mut conn).await?;
            // R1: durable cancel request first, then propagate to
            // live executor tasks (confirmation still waits for
            // prompt termination in the driver).
            for task_id in &child_ids {
                let _ = st
                    .acp_executor
                    .cancel_task(task_id, raxor_execution::CancelReason::UserRequested);
            }
            spawn_workflow_worker(st.clone(), id);
            Ok(Json(run_response(&row)).into_response())
        }
        Err(e) => {
            rollback(&mut conn).await;
            Err(e.into())
        }
    }
}

// ---------- worker ----------

#[derive(Clone)]
pub(crate) struct Claim {
    pub(crate) execution_id: String,
    pub(crate) task_id: String,
    pub(crate) transition: TemplateTransition,
    pub(crate) consumed: Vec<Value>, // token rows consumed on success
    pub(crate) failed_inputs: Vec<Value>, // failed token rows absorbed by join
    pub(crate) inputs: Vec<(String, Value)>, // handler inputs
    pub(crate) read_inputs: Vec<(String, Value)>,
    pub(crate) attempt: i64,
}

// ---------- effects/leases ledger wiring (ADR §12) ----------
//
// Every claimed transition records, in the claim transaction and
// before the handler is invoked: a lease (this worker owns the
// token binding for the transition, with fencing epoch) and — for
// live runs — an effect intent keyed by an idempotency key derived
// from run/transition/binding/attempt. The outcome settles both in
// the completion/failure/unknown/cancel transaction, so the
// Effects & leases ops panel reflects normal workflow execution,
// not only rows created through the ops API. Dry runs record the
// lease (a real scheduler claim) but no effect: mocked steps must
// not masquerade as real effects; their record is the dry-run
// anchor. An `unknown` effect is settled only by an explicit
// operator resolution, never by inference.

fn lease_owner() -> String {
    format!("raxor-server:{}", process_epoch())
}

fn effect_idempotency_key(
    run_id: &str,
    transition_key: &str,
    binding: &str,
    attempt: i64,
) -> String {
    format!("{run_id}:{transition_key}:{binding}:attempt-{attempt}")
}

/// Lease rows have no run_id column and initial token keys
/// (`initial:<place>`) repeat across runs, so the lease token_id
/// is run-scoped.
fn lease_token_id(run_id: &str, binding: &str) -> String {
    format!("{run_id}:{binding}")
}

fn claim_binding(claim: &Claim) -> String {
    let success: Vec<(String, Value)> = claim
        .consumed
        .iter()
        .map(|t| (String::new(), t.clone()))
        .collect();
    binding_key(&success, &claim.failed_inputs)
}

fn effect_class_str(transition: &TemplateTransition) -> &'static str {
    match lookup_handler(&transition.handler_key, transition.handler_schema_version) {
        Some(spec) => match spec.effect_class {
            EffectClass::Pure => "pure",
            EffectClass::LocalIdempotent => "local_idempotent",
            EffectClass::ExternalNonIdempotent => "external_non_idempotent",
        },
        // Script handlers (pinned) and anything unknown: classify
        // conservatively, as the dry-run gate does.
        None => "external_non_idempotent",
    }
}

/// Settle the effect + lease recorded for one claim, inside the
/// caller's transaction. `effect_status` is succeeded|failed|
/// unknown; unknown keeps completed_at NULL until an operator
/// resolves it. Updates only rows still intent/unknown (effect)
/// or active (lease), so replays are no-ops.
#[allow(clippy::too_many_arguments)]
async fn settle_effect_lease_conn(
    st: &AppState,
    conn: &mut AnyConnection,
    run_id: &str,
    transition_key: &str,
    binding: &str,
    attempt: i64,
    effect_status: &str,
    result: Option<Value>,
) -> anyhow::Result<()> {
    let now = now_rfc3339();
    exec_conn(
        st,
        conn,
        "UPDATE workflow_effects SET status = ?, result_json = ?, \
         completed_at = ?, \
         resolved_by = CASE WHEN status = 'unknown' \
           THEN 'operator' ELSE resolved_by END, \
         resolved_at = CASE WHEN status = 'unknown' \
           THEN ? ELSE resolved_at END \
         WHERE idempotency_key = ? \
         AND status IN ('intent', 'unknown')",
        &[
            json!(effect_status),
            result.map(|v| json!(v.to_string())).unwrap_or(Value::Null),
            if effect_status == "unknown" {
                Value::Null
            } else {
                json!(now.clone())
            },
            json!(now),
            json!(effect_idempotency_key(
                run_id,
                transition_key,
                binding,
                attempt
            )),
        ],
    )
    .await?;
    exec_conn(
        st,
        conn,
        "UPDATE workflow_leases SET status = 'released' \
         WHERE token_id = ? AND transition_id = ? AND attempt = ? \
         AND status = 'active'",
        &[
            json!(lease_token_id(run_id, binding)),
            json!(transition_key),
            json!(attempt),
        ],
    )
    .await?;
    Ok(())
}

async fn settle_claim_conn(
    st: &AppState,
    conn: &mut AnyConnection,
    run_id: &str,
    claim: &Claim,
    effect_status: &str,
    result: Option<Value>,
) -> anyhow::Result<()> {
    settle_effect_lease_conn(
        st,
        conn,
        run_id,
        &claim.transition.key,
        &claim_binding(claim),
        claim.attempt,
        effect_status,
        result,
    )
    .await
}

enum Step {
    Claimed(Box<Claim>),
    Continue,
    Wait(u64),
    Terminal,
}

/// Chat projection (LI 2026-12-26): a dialog-launched workflow run
/// is presented in the conversation history like any other run —
/// user message naming the workflow, assistant message whose
/// tool-call parts are the transition executions (same timeline
/// element a tool call inferred from renders as) and whose text
/// is the final output / human failure. No provider `runs` row:
/// deterministic-only runs stay ACP-free (WORKFLOW-ADR §5.1);
/// messages carry run_id = workflow_run_id.
pub(crate) fn workflow_chat_user_id(run_id: &str) -> String {
    format!("wf-{run_id}-user")
}
pub(crate) fn workflow_chat_assistant_id(run_id: &str) -> String {
    format!("wf-{run_id}-assistant")
}

pub(crate) async fn create_workflow_chat_projection(st: &AppState, run: &Value) {
    let Some(run_id) = run["id"].as_str() else {
        return;
    };
    let conversation_id = run["conversation_id"].clone();
    let template = fetch_one(
        &st.pool,
        "SELECT name FROM workflow_templates WHERE id = ?",
        &[run["workflow_template_id"].clone()],
    )
    .await
    .ok()
    .flatten();
    let name = template
        .as_ref()
        .and_then(|t| t["name"].as_str())
        .unwrap_or("workflow");
    let dry = run["mode"].as_str() == Some("dry_run");
    let user_text = if dry {
        format!(
            "Dry run workflow: {name} (rev {})",
            run["template_revision"]
        )
    } else {
        format!("Run workflow: {name} (rev {})", run["template_revision"])
    };
    let now = now_rfc3339();
    let _ = crate::db::execute(&st.pool,
        "INSERT INTO messages (id,conversation_id,run_id,role,content_json,parts_json,sequence,branch_id,created_at) \
         VALUES (?,?,?,'user',?,?,(SELECT COALESCE(MAX(sequence),0)+1 FROM messages WHERE conversation_id=?),'main',?) \
         ON CONFLICT(id) DO NOTHING",
        &[json!(workflow_chat_user_id(run_id)), conversation_id.clone(),
          json!(run_id), json!(json!({"text": user_text}).to_string()),
          json!(json!([{"type":"text","text":user_text}]).to_string()),
          conversation_id.clone(), json!(now.clone())]).await;
    let text = if dry {
        format!("Dry-running workflow {name} in a sandbox…")
    } else {
        format!("Running workflow {name}…")
    };
    let _ = crate::db::execute(&st.pool,
        "INSERT INTO messages (id,conversation_id,run_id,role,content_json,parts_json,sequence,branch_id,created_at) \
         VALUES (?,?,?,'assistant',?,?,(SELECT COALESCE(MAX(sequence),0)+1 FROM messages WHERE conversation_id=?),'main',?) \
         ON CONFLICT(id) DO NOTHING",
        &[json!(workflow_chat_assistant_id(run_id)), conversation_id.clone(),
          json!(run_id), json!(json!({"text": text}).to_string()),
          json!(json!([{"type":"text","text":text}]).to_string()),
          conversation_id, json!(now)]).await;
}

/// Build assistant parts + final text for a run snapshot:
/// one tool-call part per transition execution (label = transition
/// label/key, result = output, error = human message), then the
/// prominent final text (output, human failure, or running note).
pub(crate) async fn workflow_chat_parts(
    st: &AppState,
    run_id: &str,
) -> Option<(Vec<Value>, String)> {
    let run = fetch_one(
        &st.pool,
        "SELECT * FROM workflow_runs WHERE id = ?",
        &[json!(run_id)],
    )
    .await
    .ok()
    .flatten()?;
    let revision = fetch_one(
        &st.pool,
        "SELECT definition_json FROM workflow_template_revisions WHERE id = ?",
        &[run["workflow_template_revision_id"].clone()],
    )
    .await
    .ok()
    .flatten();
    let def = revision
        .map(|r| r["definition_json"].clone())
        .unwrap_or_else(|| json!({}));
    let label_of = |key: &str| -> String {
        def["transitions"]
            .as_array()
            .and_then(|ts| ts.iter().find(|t| t["key"] == key))
            .and_then(|t| t["label"].as_str().map(str::to_string))
            .unwrap_or_else(|| key.to_string())
    };
    let executions = fetch_all(
        &st.pool,
        "SELECT * FROM transition_executions WHERE workflow_run_id = ? \
         ORDER BY created_at, attempt",
        &[json!(run_id)],
    )
    .await
    .unwrap_or_default();
    let mut parts: Vec<Value> = Vec::new();
    for e in &executions {
        let key = e["transition_key"].as_str().unwrap_or("");
        let status = e["status"].as_str().unwrap_or("");
        let mut part = json!({
            "type": "tool-call",
            "toolCallId": e["id"],
            "toolName": e["handler_key"],
            "args": {"title": label_of(key), "transition_key": key,
                     "handler_key": e["handler_key"], "status": status},
            "argsText": format!("{} ({})", label_of(key),
                e["handler_key"].as_str().unwrap_or("")),
        });
        let dry_anchor = &e["output_json"]["_dry_run"];
        if dry_anchor["mocked"] == json!(true) {
            part["args"]["title"] = json!(format!("{} (dry-run mock)", label_of(key)));
            part["args"]["dry_run_mocked"] = json!(true);
            part["args"]["approval_needed"] = dry_anchor["approval_needed"].clone();
        }
        if status == "completed" && !e["output_json"].is_null() {
            part["result"] = e["output_json"].clone();
        } else if matches!(status, "failed" | "unknown" | "skipped") {
            part["isError"] = json!(true);
            part["result"] = json!(e["error_json"]["message"]
                .as_str()
                .unwrap_or("transition failed"));
        }
        parts.push(part);
    }
    let status = run["status"].as_str().unwrap_or("");
    let dry = run["mode"].as_str() == Some("dry_run");
    let text = match status {
        "completed" => {
            let output = executions
                .iter()
                .rev()
                .find(|e| e["status"] == "completed" && !e["output_json"].is_null())
                .map(|e| e["output_json"].clone())
                .unwrap_or_else(|| json!({}));
            let formatted = crate::bridge::format_workflow_output(&output);
            if dry {
                let mocked = executions
                    .iter()
                    .filter(|e| e["output_json"]["_dry_run"]["mocked"] == json!(true))
                    .count();
                format!(
                    "Dry run completed in a sandbox (original workspace untouched; \
                     {mocked} transition(s) mocked/recorded, approval needed before \
                     a live run performs those effects).\n{formatted}"
                )
            } else {
                formatted
            }
        }
        "failed" | "cancelled" => {
            let failure = &run["failure_json"];
            let message = failure["message"]
                .as_str()
                .or_else(|| {
                    executions
                        .iter()
                        .find(|e| e["status"] == "failed")
                        .and_then(|e| e["error_json"]["message"].as_str())
                })
                .unwrap_or("workflow run did not complete");
            let step = failure["transition_key"]
                .as_str()
                .map(|k| format!(" at step “{}”", label_of(k)))
                .unwrap_or_default();
            if dry {
                format!("Dry run {status}{step}: {message}")
            } else {
                format!("Workflow {status}{step}: {message}")
            }
        }
        "waiting_gate" => "Workflow is waiting for your approval — \
            decide in the approval card / Approvals queue."
            .to_string(),
        "needs_reconciliation" => "Workflow needs reconciliation: an \
            external effect outcome is unknown — resolve it in the \
            workflow inspector."
            .to_string(),
        other if dry => format!("Dry-running workflow in a sandbox… ({other})"),
        other => format!("Running workflow… ({other})"),
    };
    parts.push(json!({"type": "text", "text": text}));
    Some((parts, text))
}

/// Refresh the assistant chat message from current run state.
/// Best-effort: projection failure never fails the run.
pub(crate) async fn sync_workflow_chat_projection(st: &AppState, run_id: &str) {
    let Some((parts, text)) = workflow_chat_parts(st, run_id).await else {
        return;
    };
    let _ = crate::db::execute(
        &st.pool,
        "UPDATE messages SET content_json = ?, parts_json = ? WHERE id = ?",
        &[
            json!(json!({"text": text}).to_string()),
            json!(Value::Array(parts).to_string()),
            json!(workflow_chat_assistant_id(run_id)),
        ],
    )
    .await;
}

pub fn spawn_workflow_worker(st: AppState, run_id: String) {
    if !st.cfg.workflows_enabled {
        return;
    }
    {
        let mut guard = st.workflow_workers.lock().unwrap();
        if let Some(redrive) = guard.get_mut(&run_id) {
            // A worker is already driving this run: mark dirty so it
            // re-drives once before exiting. Dropping the spawn
            // outright loses wakeups (e.g. a gate decision landing
            // while the resume worker is still reconciling).
            *redrive = true;
            return;
        }
        guard.insert(run_id.clone(), false);
    }
    tokio::spawn(async move {
        loop {
            // Periodic chat-projection sync: agent_task/gate handlers
            // block inside execute_handler, so outcome-only sync would
            // leave chat at "Running…" while waiting for approval.
            let sync_st = st.clone();
            let sync_id = run_id.clone();
            let sync_task = tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    sync_workflow_chat_projection(&sync_st, &sync_id).await;
                }
            });
            if let Err(e) = drive_workflow_run(&st, &run_id).await {
                eprintln!("workflow worker {run_id} failed: {e:#}");
            }
            sync_task.abort();
            sync_workflow_chat_projection(&st, &run_id).await;
            let mut guard = st.workflow_workers.lock().unwrap();
            match guard.get_mut(&run_id) {
                Some(redrive) if *redrive => {
                    *redrive = false;
                }
                _ => {
                    guard.remove(&run_id);
                    break;
                }
            }
        }
    });
}

/// Resume non-terminal runs after restart (serve path): reconcile
/// stale claims first (§12 — safely retryable / queryable / waiting
/// for user / unknown), then drive what is drivable. Waiting-gate
/// and needs-reconciliation runs stay parked until a gate decision
/// or an explicit resolve command spawns a worker again.
pub async fn resume_workflow_runs(st: &AppState) {
    if !st.cfg.workflows_enabled {
        return;
    }
    if let Ok(rows) = fetch_all(
        &st.pool,
        "SELECT id FROM workflow_runs WHERE status IN \
         ('queued', 'running', 'cancel_requested', 'waiting_gate', \
          'needs_reconciliation') LIMIT 500",
        &[],
    )
    .await
    {
        for row in rows {
            if let Some(id) = row["id"].as_str() {
                let _ = reconcile_stale_run(st, id).await;
                spawn_workflow_worker(st.clone(), id.to_string());
            }
        }
    }
}

/// Drive one run to a terminal state (or until it must wait on a
/// deadline / another worker's claim). Safe to call concurrently:
/// claims serialize on the run transaction and claimed executions are
/// observed, never double-fired.
pub async fn drive_workflow_run(st: &AppState, run_id: &str) -> anyhow::Result<()> {
    let result = drive_workflow_run_inner(st, run_id).await;
    // Wave B: once a dry run reaches a terminal state, capture the
    // sandbox diff + assembled result and clean up / retain the
    // sandbox per policy. No-op for live and non-terminal runs.
    crate::dry_run::finalize_if_terminal(st, run_id).await;
    result
}

async fn drive_workflow_run_inner(st: &AppState, run_id: &str) -> anyhow::Result<()> {
    for _ in 0..10_000 {
        match claim_next(st, run_id).await? {
            Step::Terminal => return Ok(()),
            Step::Continue => continue,
            Step::Wait(ms) => {
                tokio::time::sleep(Duration::from_millis(ms.min(1000))).await;
            }
            Step::Claimed(claim) => {
                // Live from claim receipt (incl. delay) so restart
                // reconciliation never touches an owned claim.
                st.workflow_live_claims
                    .lock()
                    .unwrap()
                    .insert(claim.execution_id.clone());
                if let Some(delay) = claim.transition.delay_ms {
                    // Bounded deterministic delay; poll for cancel.
                    // Measured monotonic delay counts as queue wait
                    // (scheduled wait before handler start, R4).
                    let delay_start = Instant::now();
                    let mut waited = 0u64;
                    while waited < delay {
                        let slice = (delay - waited).min(25);
                        tokio::time::sleep(Duration::from_millis(slice)).await;
                        waited += slice;
                        if is_cancel_requested(st, run_id).await {
                            break;
                        }
                    }
                    let measured_delay_ms = delay_start.elapsed().as_millis() as i64;
                    for (table, id) in [
                        ("transition_executions", claim.execution_id.clone()),
                        ("tasks", claim.task_id.clone()),
                    ] {
                        let _ = crate::db::execute(
                            &st.pool,
                            &format!(
                                "UPDATE {table} SET started_at = ?, \
                                 monotonic_start_nanos = ?, \
                                 queue_wait_ms = CASE WHEN queue_wait_ms IS NULL \
                                   THEN NULL ELSE queue_wait_ms + ? END \
                                 WHERE id = ?"
                            ),
                            &[
                                json!(now_rfc3339()),
                                json!(monotonic_nanos()),
                                json!(measured_delay_ms),
                                json!(id),
                            ],
                        )
                        .await;
                    }
                }
                if is_cancel_requested(st, run_id).await {
                    st.workflow_live_claims
                        .lock()
                        .unwrap()
                        .remove(&claim.execution_id);
                    finalize_cancel(st, run_id).await?;
                    return Ok(());
                }
                let run = fetch_one(
                    &st.pool,
                    "SELECT * FROM workflow_runs WHERE id = ?",
                    &[json!(run_id)],
                )
                .await?
                .ok_or_else(|| anyhow::anyhow!("run vanished"))?;
                let params = run["params_json"].clone();
                let mut token_map: HashMap<String, Value> = HashMap::new();
                for (place, payload) in claim.inputs.iter().chain(claim.read_inputs.iter()) {
                    token_map.insert(place.clone(), payload.clone());
                }
                let ctx = EvalContext {
                    params: &params,
                    tokens: &token_map,
                };
                // Wave B: dry runs skip admission parking (mocked
                // effects consume no provider capacity; a parked
                // dry run would never settle). Recorded in the
                // pinned input.
                let admission = if crate::dry_run::is_dry_run(st, run_id).await {
                    AdmissionGate::Proceed
                } else {
                    admission_gate(st, run_id, &claim).await
                };
                match admission {
                    AdmissionGate::Proceed => {}
                    AdmissionGate::Cancelled => {
                        st.workflow_live_claims
                            .lock()
                            .unwrap()
                            .remove(&claim.execution_id);
                        finalize_cancel(st, run_id).await?;
                        return Ok(());
                    }
                    AdmissionGate::Rejected(failure) => {
                        st.workflow_live_claims
                            .lock()
                            .unwrap()
                            .remove(&claim.execution_id);
                        if let Some(backoff) = fail_claim(st, run_id, &claim, &failure).await? {
                            if backoff > 0 {
                                tokio::time::sleep(Duration::from_millis(backoff)).await;
                            }
                        }
                        continue;
                    }
                }
                let (sampler_stop, sampler_handle) = spawn_resource_sampler(
                    st.clone(),
                    run_id.to_string(),
                    claim.execution_id.clone(),
                    claim.task_id.clone(),
                    matches!(
                        claim.transition.handler_key.as_str(),
                        "raxor.agent_task" | "raxor.subagent_dispatch"
                    ),
                );
                let outcome = execute_handler(st, run_id, &claim, &ctx).await;
                let _ = sampler_stop.send(());
                // Await the sampler's final sample so a completed
                // run's snapshot/export already carries telemetry
                // (bounded: a stuck sampler must not hang the run).
                let _ = tokio::time::timeout(Duration::from_secs(5), sampler_handle).await;
                st.workflow_live_claims
                    .lock()
                    .unwrap()
                    .remove(&claim.execution_id);
                match outcome {
                    Ok(output) => complete_claim(st, run_id, &claim, output).await?,
                    Err(failure) if failure.error_class == "cancelled" => {
                        finalize_cancel(st, run_id).await?;
                        return Ok(());
                    }
                    Err(failure) if failure.error_class == "unknown_external_effect" => {
                        // §12: never blindly replay an ambiguous
                        // external effect; park for reconciliation.
                        mark_unknown_claim(st, run_id, &claim, &failure).await?;
                        return Ok(());
                    }
                    Err(failure) => {
                        if let Some(backoff) = fail_claim(st, run_id, &claim, &failure).await? {
                            if backoff > 0 {
                                let retry_start = Instant::now();
                                tokio::time::sleep(Duration::from_millis(backoff)).await;
                                // Measured retry delay (R4), replacing
                                // the declared backoff recorded at
                                // fail time.
                                let measured = retry_start.elapsed().as_millis() as i64;
                                for (table, id) in [
                                    ("transition_executions", claim.execution_id.clone()),
                                    ("tasks", claim.task_id.clone()),
                                ] {
                                    let _ = crate::db::execute(
                                        &st.pool,
                                        &format!(
                                            "UPDATE {table} SET retry_delay_ms = ? WHERE id = ?"
                                        ),
                                        &[json!(measured), json!(id)],
                                    )
                                    .await;
                                }
                            }
                        }
                    }
                }
                sync_workflow_chat_projection(st, run_id).await;
            }
        }
    }
    Ok(())
}

pub(crate) async fn is_cancel_requested(st: &AppState, run_id: &str) -> bool {
    fetch_one(
        &st.pool,
        "SELECT status FROM workflow_runs WHERE id = ?",
        &[json!(run_id)],
    )
    .await
    .ok()
    .flatten()
    .map(|r| r["status"] == "cancel_requested")
    .unwrap_or(false)
}

enum AdmissionGate {
    Proceed,
    Cancelled,
    Rejected(HandlerFailure),
}

/// Wave R5 admission gate before handler execution. Only declared
/// resources/policy engage it; undeclared transitions proceed
/// exactly as before. Queue polls capacity, require-user-decision
/// parks like a gate until an audited override, reject fails the
/// claim with a typed non-retryable error. Every decision is
/// persisted with its inputs (§15.19).
async fn admission_gate(st: &AppState, run_id: &str, claim: &Claim) -> AdmissionGate {
    let request = crate::telemetry::admission_request_for(&claim.transition);
    // Load template policy from the pinned revision (+ overlays).
    let def = async {
        let run = fetch_one(
            &st.pool,
            "SELECT * FROM workflow_runs WHERE id = ?",
            &[json!(run_id)],
        )
        .await
        .ok()
        .flatten()?;
        let revision = fetch_one(
            &st.pool,
            "SELECT * FROM workflow_template_revisions WHERE id = ?",
            &[run["workflow_template_revision_id"].clone()],
        )
        .await
        .ok()
        .flatten()?;
        let pinned: TemplateDefinition =
            serde_json::from_value(revision["definition_json"].clone()).ok()?;
        let overlays = fetch_all(
            &st.pool,
            "SELECT overlay_json FROM workflow_expansion_overlays \
             WHERE workflow_run_id = ? ORDER BY event_sequence, created_at",
            &[json!(run_id)],
        )
        .await
        .unwrap_or_default();
        let values: Vec<Value> = overlays.iter().map(|o| o["overlay_json"].clone()).collect();
        Some((run, merge_definition(&pinned, &values)))
    }
    .await;
    let Some((run, def)) = def else {
        return AdmissionGate::Proceed;
    };
    let policy = crate::telemetry::admission_policy_for(&def, st.cfg.admission_allow_unknown);
    if !request.is_declared() && !policy.is_declared() {
        return AdmissionGate::Proceed;
    }
    let owner_id = run["owner_id"].as_str().map(str::to_string);
    let template_id = run["workflow_template_id"].as_str().map(str::to_string);
    let deadline = claim
        .transition
        .timeout_ms
        .map(|ms| Instant::now() + Duration::from_millis(ms));
    let mut last_event_decision: Option<String> = None;
    let mut parked = false;
    loop {
        if is_cancel_requested(st, run_id).await {
            return AdmissionGate::Cancelled;
        }
        // Audited manual override bypasses capacity/unknown
        // outcomes (never hard limits: those decisions are
        // non-overridable and the override endpoint refuses them).
        let overridden = fetch_one(
            &st.pool,
            "SELECT id FROM admission_decisions \
             WHERE (transition_execution_id = ? \
                OR (workflow_run_id = ? \
                    AND transition_execution_id IS NULL)) \
               AND override_by IS NOT NULL \
             ORDER BY created_at DESC LIMIT 1",
            &[json!(claim.execution_id), json!(run_id)],
        )
        .await
        .ok()
        .flatten();
        if overridden.is_some() {
            if parked {
                restore_admission_statuses(st, run_id, claim).await;
            }
            return AdmissionGate::Proceed;
        }
        let evaluated = crate::telemetry::evaluate_admission(
            st,
            owner_id.as_deref(),
            Some(run_id),
            template_id.as_deref(),
            Some(&claim.transition.key),
            Some(&claim.execution_id),
            Some(&claim.task_id),
            Some(claim.attempt),
            &request,
            &policy,
        )
        .await;
        let (decision_id, decision) = match evaluated {
            Ok(pair) => pair,
            Err(e) => {
                return AdmissionGate::Rejected(HandlerFailure {
                    error_class: "admission_error".into(),
                    message: e.to_string(),
                    retryable: false,
                });
            }
        };
        if last_event_decision.as_deref() != Some(decision_id.as_str()) {
            last_event_decision = Some(decision_id.clone());
            let _ = append_event_standalone(
                st,
                run_id,
                "AdmissionDecided",
                json!({
                    "decision_id": decision_id,
                    "transition_key": claim.transition.key,
                    "attempt": claim.attempt,
                    "outcome": crate::telemetry::outcome_str(decision.outcome),
                    "reasons": decision.reasons,
                    "overridable": decision.overridable,
                }),
                Some(&claim.execution_id),
                Some(&claim.task_id),
            )
            .await;
        }
        use raxor_execution::admission::AdmissionOutcome;
        match decision.outcome {
            AdmissionOutcome::Admit => {
                if parked {
                    restore_admission_statuses(st, run_id, claim).await;
                }
                return AdmissionGate::Proceed;
            }
            AdmissionOutcome::Reject => {
                return AdmissionGate::Rejected(HandlerFailure {
                    error_class: "admission_rejected".into(),
                    message: format!(
                        "admission rejected (decision {decision_id}): {}",
                        decision
                            .reasons
                            .iter()
                            .map(|r| format!("{}: {}", r.code, r.detail))
                            .collect::<Vec<_>>()
                            .join("; ")
                    ),
                    retryable: false,
                });
            }
            AdmissionOutcome::Queue | AdmissionOutcome::RequireUserDecision => {
                if decision.outcome == AdmissionOutcome::RequireUserDecision && !parked {
                    parked = true;
                    // Park visibly like a gate; the override
                    // endpoint respawns/polls this same attempt.
                    let _ = crate::db::execute(
                        &st.pool,
                        "UPDATE transition_executions SET status = 'waiting_gate' \
                         WHERE id = ?",
                        &[json!(claim.execution_id)],
                    )
                    .await;
                    let _ = crate::db::execute(
                        &st.pool,
                        "UPDATE tasks SET status = 'waiting_gate' WHERE id = ?",
                        &[json!(claim.task_id)],
                    )
                    .await;
                    let _ = crate::db::execute(
                        &st.pool,
                        "UPDATE workflow_runs SET status = 'waiting_gate' \
                         WHERE id = ? AND status NOT IN \
                           ('cancel_requested', 'cancelled', 'completed', 'failed')",
                        &[json!(run_id)],
                    )
                    .await;
                }
                if let Some(deadline) = deadline {
                    if Instant::now() >= deadline {
                        return AdmissionGate::Rejected(HandlerFailure {
                            error_class: "admission_timeout".into(),
                            message: format!(
                                "admission {} exceeded transition timeout \
                                 (decision {decision_id})",
                                crate::telemetry::outcome_str(decision.outcome)
                            ),
                            retryable: false,
                        });
                    }
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
}

async fn restore_admission_statuses(st: &AppState, run_id: &str, claim: &Claim) {
    let _ = crate::db::execute(
        &st.pool,
        "UPDATE transition_executions SET status = 'claimed' WHERE id = ? \
         AND status = 'waiting_gate'",
        &[json!(claim.execution_id)],
    )
    .await;
    let _ = crate::db::execute(
        &st.pool,
        "UPDATE tasks SET status = 'running' WHERE id = ? \
         AND status = 'waiting_gate'",
        &[json!(claim.task_id)],
    )
    .await;
    let _ = crate::db::execute(
        &st.pool,
        "UPDATE workflow_runs SET status = 'running' WHERE id = ? \
         AND status = 'waiting_gate'",
        &[json!(run_id)],
    )
    .await;
}

/// POST /api/v1/workflow-runs/{id}/admission/{decision_id}/override
/// — audited manual override (§15.20). Permission-gated by
/// ownership; hard-limit/capability rejections refuse override.
pub async fn override_admission(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path((run_id, decision_id)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    owned_run(&st, &owner_id, &run_id).await?;
    let reason = body["reason"]
        .as_str()
        .map(str::trim)
        .filter(|r| !r.is_empty() && r.len() <= 1024)
        .ok_or_else(|| {
            err(
                StatusCode::BAD_REQUEST,
                "override reason is required (max 1024 chars)",
            )
        })?
        .to_string();
    let decision = fetch_one(
        &st.pool,
        "SELECT * FROM admission_decisions WHERE id = ? \
         AND workflow_run_id = ?",
        &[json!(decision_id), json!(run_id)],
    )
    .await?
    .ok_or_else(|| not_found("admission decision"))?;
    if decision["overridable"].as_i64() != Some(1) {
        return Err(err(
            StatusCode::CONFLICT,
            "this admission decision is not overridable (hard limit or capability policy)",
        ));
    }
    if decision["outcome"] == "admit" {
        return Err(err(
            StatusCode::CONFLICT,
            "decision already admits; nothing to override",
        ));
    }
    if !decision["override_by"].is_null() {
        // Idempotent replay of the same override.
        return Ok(Json(json!({
            "decision_id": decision_id,
            "outcome": decision["outcome"],
            "override_by": decision["override_by"],
            "override_at": decision["override_at"],
            "override_reason": decision["override_reason"],
        }))
        .into_response());
    }
    let now = now_rfc3339();
    crate::db::execute(
        &st.pool,
        "UPDATE admission_decisions SET override_by = ?, \
         override_at = ?, override_reason = ? WHERE id = ?",
        &[
            json!(owner_id),
            json!(now),
            json!(reason),
            json!(decision_id),
        ],
    )
    .await?;
    let _ = append_event_standalone(
        &st,
        &run_id,
        "AdmissionOverridden",
        json!({
            "decision_id": decision_id,
            "outcome": decision["outcome"],
            "override_by": owner_id,
            "reason": reason,
        }),
        decision["transition_execution_id"].as_str(),
        decision["task_id"].as_str(),
    )
    .await;
    spawn_workflow_worker(st.clone(), run_id.clone());
    Ok(Json(json!({
        "decision_id": decision_id,
        "outcome": decision["outcome"],
        "override_by": owner_id,
        "override_at": now,
        "override_reason": reason,
    }))
    .into_response())
}

/// Wave 3 contract for one claimed transition, loaded from the
/// run's pinned revision sidecar (migration 0027). Absent row /
/// unparseable sidecar = no contract (pre-Wave-3 revisions).
pub(crate) async fn contract_for_claim_pub(
    st: &AppState,
    run_id: &str,
    transition_key: &str,
) -> Option<raxor_workflow::dsl::TransitionContract> {
    let row = fetch_one(
        &st.pool,
        "SELECT r.contracts_json AS contracts_json, w.owner_id AS owner_id \
         FROM workflow_runs w JOIN workflow_template_revisions r \
         ON r.id = w.workflow_template_revision_id WHERE w.id = ?",
        &[json!(run_id)],
    )
    .await
    .ok()
    .flatten()?;
    let contracts: Vec<raxor_workflow::dsl::TransitionContract> =
        serde_json::from_value(row["contracts_json"].clone()).unwrap_or_default();
    contracts
        .into_iter()
        .find(|c| c.transition == transition_key)
}

fn contract_violation_failure(
    transition: &TemplateTransition,
    phase: &str,
    clause: &str,
) -> HandlerFailure {
    // Non-retryable by default (§7): retryable only when the
    // handler spec lists contract_violation (and fail_claim then
    // also requires the transition retry budget). Script handlers
    // have no builtin spec here, so they never auto-retry a
    // violation — labelled, conservative.
    let retryable = lookup_handler(&transition.handler_key, transition.handler_schema_version)
        .is_some_and(|spec| {
            spec.retryable_error_classes
                .iter()
                .any(|c| c == raxor_workflow::contracts::CONTRACT_VIOLATION)
        });
    HandlerFailure {
        error_class: raxor_workflow::contracts::CONTRACT_VIOLATION.into(),
        message: format!(
            "contract {phase} violated on transition {}: {clause}",
            transition.key
        ),
        retryable,
    }
}

async fn execute_handler(
    st: &AppState,
    run_id: &str,
    claim: &Claim,
    ctx: &EvalContext<'_>,
) -> Result<Value, HandlerFailure> {
    // Wave 3: resolve $param placeholders in args + mapping
    // literals against run params before any dispatch path reads
    // them (builtin, script merge, agent_task, dry-run gate).
    let mut resolved_claim = claim.clone();
    resolved_claim.transition.args =
        raxor_workflow::contracts::resolve_param_placeholders(&claim.transition.args, ctx.params)?;
    for mapping in &mut resolved_claim.transition.output_mappings {
        if let Some(literal) = &mapping.literal {
            mapping.literal = Some(raxor_workflow::contracts::resolve_param_placeholders(
                literal, ctx.params,
            )?);
        }
    }
    let claim = &resolved_claim;
    let transition = &claim.transition;
    let contract = contract_for_claim_pub(st, run_id, &transition.key).await;
    let input_hash = raxor_workflow::contracts::value_hash(&json!({
        "params": ctx.params,
        "inputs": claim.inputs.iter().map(|(p, v)| json!([p, v])).collect::<Vec<_>>(),
    }));
    // Wave 3 pre-check: requires evaluated at dispatch. The guard
    // projection usually gates enablement earlier; a contract
    // supplied without guard projection (JSON authoring) is
    // enforced here and routed like any failure (error_place /
    // failed tokens via fail_claim), never silently skipped.
    if let Some(requires) = contract.as_ref().and_then(|c| c.requires.as_ref()) {
        let eval = raxor_workflow::contracts::eval_contract_ctx(requires, ctx, None);
        let _ = append_event_standalone(
            st,
            run_id,
            "ContractChecked",
            raxor_workflow::contracts::contract_event_payload(
                &transition.key,
                "requires",
                &eval,
                &input_hash,
                None,
            ),
            Some(&claim.execution_id),
            Some(&claim.task_id),
        )
        .await;
        if !eval.passed {
            let clause = eval.failed_clause.clone().unwrap_or_default();
            let _ = append_event_standalone(
                st,
                run_id,
                "ContractViolation",
                json!({
                    "transition_key": transition.key,
                    "phase": "requires",
                    "failed_clause": clause,
                    "error_class": raxor_workflow::contracts::CONTRACT_VIOLATION,
                    "error_place": transition.error_place,
                }),
                Some(&claim.execution_id),
                Some(&claim.task_id),
            )
            .await;
            return Err(contract_violation_failure(transition, "requires", &clause));
        }
    }
    // Wave B side-effect gating: in a dry run, external /
    // non-idempotent / network / agent effects are mocked or
    // recorded (never executed against real systems); pure and
    // local-idempotent handlers execute inside the sandbox.
    let dry_gate = crate::dry_run::gate_transition(st, run_id, claim).await;
    let dry_anchor = match &dry_gate {
        Some(Ok(crate::dry_run::Gate::Mock { anchor, .. })) => Some(anchor.clone()),
        Some(Ok(crate::dry_run::Gate::Execute { anchor })) => Some(anchor.clone()),
        _ => None,
    };
    let output = if let Some(gate) = dry_gate {
        match gate? {
            crate::dry_run::Gate::Mock { output, .. } => output,
            crate::dry_run::Gate::Execute { .. } => {
                execute_handler_live(st, run_id, claim, ctx).await?
            }
        }
    } else {
        execute_handler_live(st, run_id, claim, ctx).await?
    };
    let output = match dry_anchor {
        Some(anchor) => {
            let mut output = if output.is_object() {
                output
            } else {
                json!({ "value": output })
            };
            if let Some(obj) = output.as_object_mut() {
                obj.insert("_dry_run".into(), anchor);
            }
            output
        }
        None => output,
    };
    let mapped = finish_handler_output(transition, ctx, output)?;
    // Wave 3 post-check: ensures over the mapped output (the token
    // downstream places will see). A violation is a typed
    // contract_violation failure routed via error_place / failed
    // tokens — never passed silently into the next place (the
    // tier-laundering path, RSI-PLAN §7).
    if let Some(contract) = &contract {
        let output_hash = raxor_workflow::contracts::value_hash(&mapped);
        if let Some(ensures) = &contract.ensures {
            let eval = raxor_workflow::contracts::eval_contract_ctx(ensures, ctx, Some(&mapped));
            let _ = append_event_standalone(
                st,
                run_id,
                "ContractChecked",
                raxor_workflow::contracts::contract_event_payload(
                    &transition.key,
                    "ensures",
                    &eval,
                    &input_hash,
                    Some(&output_hash),
                ),
                Some(&claim.execution_id),
                Some(&claim.task_id),
            )
            .await;
            if !eval.passed {
                let clause = eval.failed_clause.clone().unwrap_or_default();
                let _ = append_event_standalone(
                    st,
                    run_id,
                    "ContractViolation",
                    json!({
                        "transition_key": transition.key,
                        "phase": "ensures",
                        "failed_clause": clause,
                        "error_class": raxor_workflow::contracts::CONTRACT_VIOLATION,
                        "error_place": transition.error_place,
                        "output_hash": output_hash,
                    }),
                    Some(&claim.execution_id),
                    Some(&claim.task_id),
                )
                .await;
                return Err(contract_violation_failure(transition, "ensures", &clause));
            }
        }
        // Effect audit vs declared (§7): observed class atom +
        // approval anchor + registered script permissions. Under
        // sandbox backend `none` observation is partial
        // (declared-not-enforced) and the record says so.
        if !contract.effects.is_empty() {
            let mut observed = vec![effect_class_str(transition).to_string()];
            if mapped["approval_ids"]
                .as_array()
                .is_some_and(|a| !a.is_empty())
            {
                observed.push("approval".into());
            }
            if transition.handler_pin.is_some() {
                if let Ok(Some(run)) = fetch_one(
                    &st.pool,
                    "SELECT owner_id FROM workflow_runs WHERE id = ?",
                    &[json!(run_id)],
                )
                .await
                {
                    if let Some(owner_id) = run["owner_id"].as_str() {
                        // Audit against ALL registered entries, not just
                        // current: a published revision pins the handler
                        // commit at publish time, and re-registering the
                        // pack (new commit) must not make the pin
                        // unfindable and launder observed effects into
                        // the conservative external_non_idempotent
                        // default (sole run 2027-01-02: pure resolve
                        // contract-violation after pack update).
                        if let Ok(current) =
                            crate::handler_registry::all_registered(st, owner_id).await
                        {
                            if let Some(h) = current
                                .iter()
                                .find(|h| h.pin.as_ref() == transition.handler_pin.as_ref())
                            {
                                // Registered script handler: observed class
                                // is its declared spec, not the conservative
                                // unknown-handler default.
                                observed[0] = match h.spec.effect_class {
                                    raxor_workflow::template::EffectClass::Pure => "pure",
                                    raxor_workflow::template::EffectClass::LocalIdempotent => {
                                        "local_idempotent"
                                    }
                                    raxor_workflow::template::EffectClass::ExternalNonIdempotent => {
                                        "external_non_idempotent"
                                    }
                                }
                                .to_string();
                                if h.network {
                                    observed.push("network".into());
                                }
                                match h.workspace_permission.as_str() {
                                    "write" => observed.push("fs.write".into()),
                                    "read" => observed.push("fs.read".into()),
                                    _ => {}
                                }
                            }
                        }
                    }
                }
            }
            let undeclared = raxor_workflow::contracts::audit_effects(&contract.effects, &observed);
            let _ = append_event_standalone(
                st,
                run_id,
                "ContractEffectAudit",
                json!({
                    "transition_key": transition.key,
                    "declared": contract.effects,
                    "observed": observed,
                    "undeclared": undeclared,
                    "sandbox_backend": st.cfg.sandbox.backend.as_str(),
                    "observation": if st.cfg.sandbox.backend.as_str() == "none" {
                        "partial_declared_not_enforced"
                    } else {
                        "sandbox_backend_configured"
                    },
                }),
                Some(&claim.execution_id),
                Some(&claim.task_id),
            )
            .await;
            // Declared pure but observed non-pure is a violation,
            // not just an audit note: false purity is exactly what
            // publish cross-check exists to prevent, and a registry
            // change since publish must not launder it at runtime.
            // Other undeclared atoms (e.g. approval) are audit-only.
            if contract.effects.iter().any(|e| e == "pure")
                && observed
                    .iter()
                    .any(|o| o == "local_idempotent" || o == "external_non_idempotent")
            {
                let clause = format!("declared effects [pure] but observed {observed:?}");
                let _ = append_event_standalone(
                    st,
                    run_id,
                    "ContractViolation",
                    json!({
                        "transition_key": transition.key,
                        "phase": "effects",
                        "failed_clause": clause,
                        "error_class": raxor_workflow::contracts::CONTRACT_VIOLATION,
                        "error_place": transition.error_place,
                    }),
                    Some(&claim.execution_id),
                    Some(&claim.task_id),
                )
                .await;
                return Err(contract_violation_failure(transition, "effects", &clause));
            }
        }
    }
    Ok(mapped)
}

/// Wave 4 sub-workflow dispatch (`raxor.subworkflow`, plan §9
/// Wave 4; decision: pinned-revision invocation, not publish-time
/// inlining — the child revision is resolved at dispatch and
/// recorded on the child run + output anchor, so a republish
/// between parent publish and run is visible, never silent).
/// Args: {workflow: <name>} or {template_id, template_revision_id?};
/// remaining args (or args.params) become child params, with
/// input-token fields filling declared params not in args.
/// Bounds: nesting depth <= 4, ancestor template cycle rejected,
/// transition timeout_ms caps the wait (default 30 min).
/// Cancellation: parent cancel propagates to the child run.
const MAX_SUBWORKFLOW_DEPTH: i64 = 4;

async fn execute_subworkflow(
    st: &AppState,
    run_id: &str,
    claim: &Claim,
    ctx: &EvalContext<'_>,
) -> Result<Value, HandlerFailure> {
    let fail = |class: &str, message: String| HandlerFailure {
        error_class: class.into(),
        message,
        retryable: false,
    };
    let args = &claim.transition.args;
    let parent = fetch_one(
        &st.pool,
        "SELECT * FROM workflow_runs WHERE id = ?",
        &[json!(run_id)],
    )
    .await
    .map_err(|e| fail("internal", e.to_string()))?
    .ok_or_else(|| fail("internal", "parent run vanished".into()))?;
    let owner_id = parent["owner_id"].as_str().unwrap_or_default().to_string();
    let depth = parent["subworkflow_depth"].as_i64().unwrap_or(0);
    if depth >= MAX_SUBWORKFLOW_DEPTH {
        return Err(fail(
            "subworkflow_depth_exceeded",
            format!("sub-workflow nesting depth {depth} reached cap {MAX_SUBWORKFLOW_DEPTH}"),
        ));
    }
    let template_id = if let Some(id) = args["template_id"].as_str() {
        owned_template(st, &owner_id, id)
            .await
            .map_err(|e| fail("subworkflow_not_found", e.1))?;
        id.to_string()
    } else if let Some(name) = args["workflow"].as_str() {
        let rows = fetch_all(
            &st.pool,
            "SELECT * FROM workflow_templates WHERE name = ? \
             AND (owner_id = ? OR owner_id = 'system') AND archived_at IS NULL",
            &[json!(name), json!(owner_id)],
        )
        .await
        .map_err(|e| fail("internal", e.to_string()))?;
        let owned: Vec<&Value> = rows
            .iter()
            .filter(|r| r["owner_id"].as_str() == Some(owner_id.as_str()))
            .collect();
        let chosen = if owned.len() == 1 {
            Some(owned[0])
        } else if owned.len() > 1 {
            return Err(fail(
                "subworkflow_ambiguous",
                format!(
                    "sub-workflow name {name:?} matches {} owner templates; \
                     rename/archive duplicates or use template_id",
                    owned.len()
                ),
            ));
        } else {
            rows.iter().find(|r| r["owner_id"] == "system")
        };
        chosen
            .and_then(|r| r["id"].as_str().map(str::to_string))
            .ok_or_else(|| {
                fail(
                    "subworkflow_not_found",
                    format!("no workflow template named {name:?}"),
                )
            })?
    } else {
        return Err(fail(
            "validation",
            "raxor.subworkflow needs args.workflow (name) or args.template_id".into(),
        ));
    };
    // Cycle check over the ancestor template chain.
    {
        let mut cursor = Some(parent.clone());
        let mut hops = 0;
        while let Some(run) = cursor {
            if run["workflow_template_id"].as_str() == Some(template_id.as_str()) {
                return Err(fail(
                    "subworkflow_cycle",
                    format!(
                        "sub-workflow template {template_id} already in the \
                         ancestor chain; refusing recursive dispatch"
                    ),
                ));
            }
            hops += 1;
            if hops > MAX_SUBWORKFLOW_DEPTH + 2 {
                break;
            }
            cursor = match run["parent_run_id"].as_str() {
                Some(parent_id) => fetch_one(
                    &st.pool,
                    "SELECT * FROM workflow_runs WHERE id = ?",
                    &[json!(parent_id)],
                )
                .await
                .ok()
                .flatten(),
                None => None,
            };
        }
    }
    let mut params = match args.get("params") {
        Some(p) if p.is_object() => p.clone(),
        _ => {
            let mut map = Map::new();
            if let Some(obj) = args.as_object() {
                for (k, v) in obj {
                    if !["workflow", "template_id", "template_revision_id"].contains(&k.as_str()) {
                        map.insert(k.clone(), v.clone());
                    }
                }
            }
            Value::Object(map)
        }
    };
    if let Some(obj) = params.as_object_mut() {
        for (_place, payload) in &claim.inputs {
            if let Some(fields) = payload.as_object() {
                for (k, v) in fields {
                    obj.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
        }
        if let Some(parent_params) = ctx.params.as_object() {
            for (k, v) in parent_params {
                obj.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
    }
    let mut body = json!({
        "conversation_id": parent["conversation_id"],
        "template_id": template_id,
        "params": params,
    });
    if let Some(revision_id) = args["template_revision_id"].as_str() {
        body["template_revision_id"] = json!(revision_id);
    }
    if !parent["workspace_id"].is_null() {
        body["workspace_id"] = parent["workspace_id"].clone();
    }
    if !parent["worktree_id"].is_null() {
        body["worktree_id"] = parent["worktree_id"].clone();
    }
    // Deterministic idempotency: a parent retry reattaches to the
    // same child instead of dispatching twice.
    let idempotency_key = format!(
        "subworkflow:{run_id}:{}:{}",
        claim.transition.key, claim.attempt
    );
    let (_status, child) = create_run_inner(st.clone(), owner_id.clone(), idempotency_key, body)
        .await
        .map_err(|e| fail("subworkflow_create_failed", e.1))?;
    let child_run_id = child["workflow_run_id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let _ = crate::db::execute(
        &st.pool,
        "UPDATE workflow_runs SET parent_run_id = ?, \
         parent_transition_execution_id = ?, subworkflow_depth = ? \
         WHERE id = ?",
        &[
            json!(run_id),
            json!(claim.execution_id),
            json!(depth + 1),
            json!(child_run_id),
        ],
    )
    .await;
    let _ = append_event_standalone(
        st,
        run_id,
        "SubworkflowDispatched",
        json!({
            "transition_key": claim.transition.key,
            "child_run_id": child_run_id,
            "child_template_id": template_id,
            "child_template_revision": child["template_revision"],
            "child_template_hash": child["template_hash"],
            "depth": depth + 1,
        }),
        Some(&claim.execution_id),
        Some(&claim.task_id),
    )
    .await;
    let timeout_ms = claim.transition.timeout_ms.unwrap_or(30 * 60 * 1000).max(1);
    let started = Instant::now();
    loop {
        if is_cancel_requested(st, run_id).await {
            let _ = crate::db::execute(
                &st.pool,
                "UPDATE workflow_runs SET status = 'cancel_requested', \
                 cancel_requested_at = COALESCE(cancel_requested_at, ?) \
                 WHERE id = ? AND status NOT IN \
                 ('completed','failed','cancelled','cancel_requested')",
                &[json!(now_rfc3339()), json!(child_run_id)],
            )
            .await;
            spawn_workflow_worker(st.clone(), child_run_id.clone());
            return Err(fail(
                "cancelled",
                "parent run cancelled; child sub-workflow cancel requested".into(),
            ));
        }
        let child_row = fetch_one(
            &st.pool,
            "SELECT * FROM workflow_runs WHERE id = ?",
            &[json!(child_run_id)],
        )
        .await
        .map_err(|e| fail("internal", e.to_string()))?
        .ok_or_else(|| fail("internal", "child run vanished".into()))?;
        match child_row["status"].as_str().unwrap_or("") {
            "completed" => {
                let revision = fetch_one(
                    &st.pool,
                    "SELECT definition_json FROM workflow_template_revisions WHERE id = ?",
                    &[child_row["workflow_template_revision_id"].clone()],
                )
                .await
                .ok()
                .flatten();
                let end_places: Vec<String> = revision
                    .as_ref()
                    .and_then(|r| {
                        serde_json::from_value::<TemplateDefinition>(r["definition_json"].clone())
                            .ok()
                    })
                    .map(|def| {
                        def.places
                            .iter()
                            .filter(|p| p.is_end)
                            .map(|p| p.key.clone())
                            .collect()
                    })
                    .unwrap_or_default();
                let tokens = fetch_all(
                    &st.pool,
                    "SELECT place_key, payload_json FROM workflow_tokens \
                     WHERE workflow_run_id = ? AND state = 'active' \
                     ORDER BY created_at",
                    &[json!(child_run_id)],
                )
                .await
                .unwrap_or_default();
                let end_tokens: Vec<&Value> = tokens
                    .iter()
                    .filter(|t| {
                        t["place_key"]
                            .as_str()
                            .is_some_and(|p| end_places.iter().any(|e| e == p))
                    })
                    .collect();
                let mut output = match end_tokens.as_slice() {
                    [only] => only["payload_json"].clone(),
                    [] => json!({}),
                    many => json!({
                        "results": many
                            .iter()
                            .map(|t| t["payload_json"].clone())
                            .collect::<Vec<_>>()
                    }),
                };
                if !output.is_object() {
                    output = json!({"value": output});
                }
                if let Some(obj) = output.as_object_mut() {
                    obj.insert(
                        "_subworkflow".into(),
                        json!({
                            "child_run_id": child_run_id,
                            "child_template_id": template_id,
                            "child_template_revision": child_row["template_revision"],
                            "child_template_hash": child_row["template_hash"],
                            "depth": depth + 1,
                        }),
                    );
                }
                return Ok(output);
            }
            "failed" | "cancelled" => {
                return Err(fail(
                    "subworkflow_failed",
                    format!(
                        "child sub-workflow run {child_run_id} {}: {}",
                        child_row["status"].as_str().unwrap_or("failed"),
                        child_row["failure_json"]
                    ),
                ));
            }
            "needs_reconciliation" => {
                return Err(fail(
                    "unknown_external_effect",
                    format!(
                        "child sub-workflow run {child_run_id} needs reconciliation; \
                         parent parks rather than replaying"
                    ),
                ));
            }
            _ => {
                if started.elapsed().as_millis() as u64 > timeout_ms {
                    return Err(fail(
                        "subworkflow_timeout",
                        format!(
                            "child sub-workflow run {child_run_id} did not finish \
                             within {timeout_ms}ms (child left running; cancel \
                             it from the run inspector if unwanted)"
                        ),
                    ));
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
}

async fn execute_handler_live(
    st: &AppState,
    run_id: &str,
    claim: &Claim,
    ctx: &EvalContext<'_>,
) -> Result<Value, HandlerFailure> {
    let transition = &claim.transition;
    // RSI R5: a package-installed transition may not exceed the
    // capabilities granted at install review (subset of the
    // signed manifest); removed/denied packages refuse here.
    crate::packages::enforce_package_grant(st, run_id, transition).await?;
    let output = if transition.handler_key == "raxor.agent_task" {
        // Wave R1: agent tasks route through the ACP executor
        // adapter (TaskExecutor start/attach/cancel/inspect/
        // resume_gate), not a direct inline ACP call.
        execute_agent_task_via_executor(st, run_id, claim, ctx).await?
    } else if transition.handler_key == "raxor.subagent_dispatch" {
        execute_subagent_dispatch(st, run_id, claim, ctx).await?
    } else if transition.handler_key == "raxor.subworkflow" {
        execute_subworkflow(st, run_id, claim, ctx).await?
    } else if transition.handler_key == "raxor.lake_put" {
        crate::token_lake::execute_lake_put(st, run_id, claim).await?
    } else if transition.handler_key == "raxor.lake_query" {
        crate::token_lake::execute_lake_query(st, run_id, claim).await?
    } else if transition.handler_key == "raxor.hitl_handoff" {
        crate::handoff::execute_hitl_handoff(st, run_id, claim).await?
    } else if transition.handler_key == "builtin.copy_artifact" {
        copy_artifact(st, run_id, claim).await?
    } else if transition.handler_key == "builtin.latest_file" {
        latest_file(st, run_id, claim, ctx).await?
    } else if transition.handler_key == "builtin.read_first_line" {
        read_first_line(st, run_id, claim, ctx).await?
    } else if transition.handler_pin.is_some()
        || lookup_handler(&transition.handler_key, transition.handler_schema_version).is_none()
    {
        // Git-registry script handler (pinned entry, stored source).
        crate::handler_registry::execute_script_handler(st, run_id, claim, ctx.params).await?
    } else {
        execute_builtin(
            &transition.handler_key,
            &transition.args,
            &claim.inputs,
            ctx,
        )?
    };
    Ok(output)
}

/// Output mappings + anchor preservation (agent/script/dry-run
/// anchors survive mappings so provenance is never mapped away).
fn finish_handler_output(
    transition: &TemplateTransition,
    ctx: &EvalContext<'_>,
    output: Value,
) -> Result<Value, HandlerFailure> {
    let anchors: Vec<(String, Value)> = [
        "_expansion",
        "provider_run_id",
        "session_record_id",
        "profile_id",
        "profile_revision",
        "artifact_id",
        "artifact_ids",
        "tool_call_ids",
        "approval_ids",
        "elicitation_ids",
        "context_package_hash",
        "session_setup",
        "session_resumed",
        "executor_key",
        "child_task_ids",
        "join_policy",
        "children",
        "_script_handler",
        "_dry_run",
    ]
    .iter()
    .filter_map(|k| output.get(*k).map(|v| (k.to_string(), v.clone())))
    .collect();
    let mut mapped = apply_mappings(&transition.output_mappings, ctx, output)?;
    if matches!(
        transition.handler_key.as_str(),
        "raxor.agent_task" | "raxor.subagent_dispatch"
    ) || transition.handler_pin.is_some()
        || anchors.iter().any(|(k, _)| k == "_dry_run")
    {
        if !mapped.is_object() {
            mapped = json!({"value": mapped});
        }
        if let Some(obj) = mapped.as_object_mut() {
            for (k, v) in anchors {
                obj.entry(k).or_insert(v);
            }
        }
    }
    Ok(mapped)
}

async fn copy_artifact(
    st: &AppState,
    run_id: &str,
    claim: &Claim,
) -> Result<Value, HandlerFailure> {
    let artifact_id = claim.transition.args["artifact_id"]
        .as_str()
        .map(|s| s.to_string())
        .or_else(|| {
            claim
                .inputs
                .iter()
                .find_map(|(_, p)| p["artifact_id"].as_str().map(|s| s.to_string()))
        })
        .ok_or_else(|| HandlerFailure {
            error_class: "validation".into(),
            message: "builtin.copy_artifact needs args.artifact_id or an input artifact_id".into(),
            retryable: false,
        })?;
    let source = fetch_one(
        &st.pool,
        "SELECT * FROM artifacts WHERE id = ? AND deleted_at IS NULL",
        &[json!(artifact_id)],
    )
    .await
    .map_err(|e| HandlerFailure {
        error_class: "internal".into(),
        message: e.to_string(),
        retryable: false,
    })?
    .ok_or_else(|| HandlerFailure {
        error_class: "artifact_not_found".into(),
        message: format!("artifact {artifact_id} not found"),
        retryable: true,
    })?;
    // Deterministic copy id: a retry of this binding reuses the copy
    // (local_idempotent), never duplicates it.
    let binding = claim
        .consumed
        .iter()
        .filter_map(|t| t["token_key"].as_str())
        .collect::<Vec<_>>()
        .join("+");
    let copy_id = format!(
        "wfcopy-{}",
        &sha256_hex(format!("{run_id}:{}:{binding}", claim.transition.key).as_bytes())[..32]
    );
    let now = now_rfc3339();
    crate::db::execute(
        &st.pool,
        "INSERT INTO artifacts (id, conversation_id, name, storage_key, \
         content_hash, mime_type, byte_size, metadata_json, retention_class, \
         created_at, updated_at) VALUES (?,?,?,?,?,?,?,?,?,?,?) \
         ON CONFLICT(id) DO NOTHING",
        &[
            json!(copy_id),
            source["conversation_id"].clone(),
            source["name"].clone(),
            source["storage_key"].clone(),
            source["content_hash"].clone(),
            source["mime_type"].clone(),
            source["byte_size"].clone(),
            json!(json!({
                "copied_from": artifact_id,
                "workflow_run_id": run_id,
                "transition_key": claim.transition.key,
            })
            .to_string()),
            source["retention_class"].clone(),
            json!(now.clone()),
            json!(now),
        ],
    )
    .await
    .map_err(|e| HandlerFailure {
        error_class: "internal".into(),
        message: e.to_string(),
        retryable: false,
    })?;
    Ok(json!({
        "artifact_id": copy_id,
        "source_artifact_id": artifact_id,
        "copied": true,
    }))
}

// ---------- builtin.latest_file / builtin.read_first_line ----------
//
// Read-only workspace file handlers. Authorization model: the
// workflow run's workspace/worktree binding IS the grant — the
// user bound that workspace to the conversation/run, and these
// handlers may only read inside its canonical root. No separate
// capability grant or approval gate is consulted (nothing is
// mutated, nothing leaves the root); escapes and symlink escapes
// are rejected, symlinked directories are never descended.

/// Cap on the returned first line, in chars.
pub const MAX_FIRST_LINE_CHARS: usize = 8192;
/// Bytes read while looking for the first newline.
const MAX_FIRST_LINE_BYTES: u64 = 262_144;
/// Directory entries scanned by one latest_file execution.
const MAX_SCAN_ENTRIES: usize = 100_000;

fn file_validation(message: impl Into<String>) -> HandlerFailure {
    HandlerFailure {
        error_class: "validation".into(),
        message: message.into(),
        retryable: false,
    }
}

/// Canonical root for a run: its worktree, else its workspace,
/// else the conversation's primary worktree/workspace binding
/// (legacy runs created before binding defaulting). No binding is
/// a clear validation failure, never a fallback to the lake dir
/// or process cwd.
pub(crate) async fn workspace_root_for_run(
    st: &AppState,
    run_id: &str,
) -> Result<std::path::PathBuf, HandlerFailure> {
    // Wave B: a dry run's workspace handlers execute against the
    // isolated sandbox snapshot, never the bound original workspace.
    if let Some(ctx) = crate::dry_run::context_for_run(st, run_id).await {
        let root = ctx.sandbox_root.clone();
        if !root.is_dir() {
            return Err(file_validation(format!(
                "dry-run sandbox {} is missing (cleaned up or removed); \
                 start a new dry run",
                root.display()
            )));
        }
        return Ok(root);
    }
    let run = fetch_one(
        &st.pool,
        "SELECT workspace_id, worktree_id, conversation_id \
         FROM workflow_runs WHERE id = ?",
        &[json!(run_id)],
    )
    .await
    .map_err(|e| HandlerFailure {
        error_class: "internal".into(),
        message: e.to_string(),
        retryable: false,
    })?
    .ok_or_else(|| file_validation("workflow run not found"))?;
    let mut worktree_id = run["worktree_id"].as_str().map(str::to_string);
    let mut workspace_id = run["workspace_id"].as_str().map(str::to_string);
    if worktree_id.is_none() && workspace_id.is_none() {
        if let Ok(Some(conv)) = fetch_one(
            &st.pool,
            "SELECT primary_workspace_id, primary_worktree_id \
             FROM conversations WHERE id = ?",
            &[run["conversation_id"].clone()],
        )
        .await
        {
            worktree_id = conv["primary_worktree_id"].as_str().map(str::to_string);
            workspace_id = conv["primary_workspace_id"].as_str().map(str::to_string);
        }
    }
    let root_path = if let Some(wt) = &worktree_id {
        fetch_one(
            &st.pool,
            "SELECT root_path FROM workspace_worktrees WHERE id = ?",
            &[json!(wt)],
        )
        .await
        .ok()
        .flatten()
        .and_then(|r| r["root_path"].as_str().map(str::to_string))
    } else if let Some(ws) = &workspace_id {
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
    };
    let Some(root_path) = root_path else {
        return Err(file_validation(
            "workflow run has no workspace/worktree bound; bind a workspace \
             to the conversation (or pass workspace_id) — the workspace \
             binding is the authorization grant for workspace file handlers",
        ));
    };
    let root = std::fs::canonicalize(&root_path).map_err(|e| {
        file_validation(format!(
            "bound workspace root {root_path} is not accessible: {e}"
        ))
    })?;
    if !root.is_dir() {
        return Err(file_validation(format!(
            "bound workspace root {root_path} is not a directory"
        )));
    }
    Ok(root)
}

/// Handler argument resolution: transition args win, then run
/// params, then the first input token carrying the field.
fn handler_arg(
    args: &Value,
    ctx: &EvalContext<'_>,
    inputs: &[(String, Value)],
    key: &str,
) -> Option<Value> {
    args.get(key)
        .cloned()
        .or_else(|| ctx.params.get(key).cloned())
        .or_else(|| inputs.iter().find_map(|(_, p)| p.get(key).cloned()))
}

/// Resolve a candidate path inside the canonical root, rejecting
/// `..` and symlink escapes (raxor-core containment).
fn resolve_in_root(
    root: &std::path::Path,
    candidate: &str,
    what: &str,
) -> Result<std::path::PathBuf, HandlerFailure> {
    raxor_core::resolve_within(root, candidate).map_err(|e| {
        file_validation(format!(
            "{what} {candidate:?} is not inside the bound workspace root: {e}"
        ))
    })
}

fn relative_slash(root: &std::path::Path, path: &std::path::Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join("/")
}

/// `builtin.latest_file`: latest regular file by mtime (ties:
/// lexicographically smallest relative path) under `directory`
/// (relative subpath of the root, default "."), optionally
/// `recursive` (default false; symlinked dirs never descended,
/// symlink files counted only when their target stays in-root).
/// Output `{path (relative), name, modified_at_ms, size}`.
async fn latest_file(
    st: &AppState,
    run_id: &str,
    claim: &Claim,
    ctx: &EvalContext<'_>,
) -> Result<Value, HandlerFailure> {
    let root = workspace_root_for_run(st, run_id).await?;
    let directory = match handler_arg(&claim.transition.args, ctx, &claim.inputs, "directory") {
        None => ".".to_string(),
        Some(v) => v
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .ok_or_else(|| file_validation("directory must be a non-empty string"))?,
    };
    if std::path::Path::new(&directory).is_absolute() {
        return Err(file_validation(format!(
            "directory {directory:?} must be a workspace-relative subpath"
        )));
    }
    let recursive = match handler_arg(&claim.transition.args, ctx, &claim.inputs, "recursive") {
        None => false,
        Some(v) => v
            .as_bool()
            .ok_or_else(|| file_validation("recursive must be a boolean"))?,
    };
    let start = resolve_in_root(&root, &directory, "directory")?;
    if !start.is_dir() {
        return Err(file_validation(format!(
            "directory {directory:?} does not exist inside the bound workspace"
        )));
    }
    // Filesystem walk is blocking; keep it off the async worker.
    tokio::task::spawn_blocking(move || scan_latest_file(&root, &start, recursive))
        .await
        .map_err(|e| HandlerFailure {
            error_class: "internal".into(),
            message: format!("latest_file scan task failed: {e}"),
            retryable: false,
        })?
}

fn scan_latest_file(
    root: &std::path::Path,
    start: &std::path::Path,
    recursive: bool,
) -> Result<Value, HandlerFailure> {
    let mut best: Option<(i64, String, String, u64)> = None; // (mtime_ms, rel, name, size)
    let mut stack: Vec<std::path::PathBuf> = vec![start.to_path_buf()];
    let mut scanned = 0usize;
    let mut first_dir = true;
    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if first_dir => {
                return Err(file_validation(format!(
                    "directory {} is not readable: {e}",
                    relative_slash(root, &dir)
                )));
            }
            Err(_) => continue, // unreadable subdir: skip, never guess
        };
        first_dir = false;
        for entry in entries {
            let Ok(entry) = entry else { continue };
            scanned += 1;
            if scanned > MAX_SCAN_ENTRIES {
                return Err(file_validation(format!(
                    "directory scan exceeded {MAX_SCAN_ENTRIES} entries; \
                     narrow the directory parameter"
                )));
            }
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                if recursive {
                    stack.push(path);
                }
                continue;
            }
            if !file_type.is_file() && !file_type.is_symlink() {
                continue;
            }
            // Canonical target must stay inside the root (symlink
            // escape rejection); metadata follows the link.
            let Ok(canon) = std::fs::canonicalize(&path) else {
                continue;
            };
            if !canon.starts_with(root) || !canon.is_file() {
                continue;
            }
            let Ok(meta) = std::fs::metadata(&canon) else {
                continue;
            };
            let modified_at_ms = meta
                .modified()
                .ok()
                .map(|t| match t.duration_since(std::time::UNIX_EPOCH) {
                    Ok(d) => d.as_millis() as i64,
                    Err(e) => -(e.duration().as_millis() as i64),
                })
                .unwrap_or(0);
            let rel = relative_slash(root, &canon);
            let name = canon
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let better = match &best {
                None => true,
                Some((best_ms, best_rel, _, _)) => {
                    modified_at_ms > *best_ms || (modified_at_ms == *best_ms && rel < *best_rel)
                }
            };
            if better {
                best = Some((modified_at_ms, rel, name, meta.len()));
            }
        }
    }
    let Some((modified_at_ms, path, name, size)) = best else {
        return Err(HandlerFailure {
            error_class: "no_file_found".into(),
            message: "no file found in the bound workspace directory — bind/select a workspace containing files, choose a subdirectory, or enable recursive".into(),
            retryable: false,
        });
    };
    Ok(json!({
        "path": path,
        "name": name,
        "modified_at_ms": modified_at_ms,
        "size": size,
    }))
}

/// `builtin.read_first_line`: first line of the file named by
/// args.path, else the input token's `path`
/// (builtin.latest_file output), else params.path. The path must
/// resolve inside the bound root (symlink escapes rejected). The
/// line is capped at MAX_FIRST_LINE_CHARS chars (`truncated`
/// flags a longer line). Output `{path, first_line, truncated}`.
async fn read_first_line(
    st: &AppState,
    run_id: &str,
    claim: &Claim,
    ctx: &EvalContext<'_>,
) -> Result<Value, HandlerFailure> {
    let root = workspace_root_for_run(st, run_id).await?;
    // Input token path beats params.path here: the latest_file ->
    // read_first_line chain carries the path on the token.
    let path_value = claim
        .transition
        .args
        .get("path")
        .cloned()
        .or_else(|| {
            claim
                .inputs
                .iter()
                .find_map(|(_, p)| p.get("path").cloned())
        })
        .or_else(|| ctx.params.get("path").cloned());
    let Some(path_value) = path_value else {
        return Err(file_validation(
            "builtin.read_first_line needs args.path or an input token path",
        ));
    };
    let candidate = path_value
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| file_validation("path must be a non-empty string"))?
        .to_string();
    let resolved = resolve_in_root(&root, &candidate, "path")?;
    let canon = std::fs::canonicalize(&resolved).map_err(|_| {
        file_validation(format!(
            "path {candidate:?} does not exist inside the bound workspace"
        ))
    })?;
    if !canon.starts_with(&root) {
        return Err(file_validation(format!(
            "path {candidate:?} escapes the bound workspace root"
        )));
    }
    if !canon.is_file() {
        return Err(file_validation(format!(
            "path {candidate:?} is not a regular file"
        )));
    }
    let rel = relative_slash(&root, &canon);
    tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let file = std::fs::File::open(&canon)
            .map_err(|e| file_validation(format!("path {rel:?} is not readable: {e}")))?;
        let mut buf = Vec::new();
        file.take(MAX_FIRST_LINE_BYTES)
            .read_to_end(&mut buf)
            .map_err(|e| file_validation(format!("path {rel:?} read failed: {e}")))?;
        let hit_cap = buf.len() as u64 >= MAX_FIRST_LINE_BYTES;
        let line_bytes = match buf.iter().position(|b| *b == b'\n') {
            Some(i) => &buf[..i],
            None => &buf[..],
        };
        let line_bytes = line_bytes.strip_suffix(b"\r").unwrap_or(line_bytes);
        let text = String::from_utf8_lossy(line_bytes);
        let truncated =
            hit_cap && !buf.contains(&b'\n') || text.chars().count() > MAX_FIRST_LINE_CHARS;
        let first_line: String = text.chars().take(MAX_FIRST_LINE_CHARS).collect();
        Ok(json!({
            "path": rel,
            "first_line": first_line,
            "truncated": truncated,
        }))
    })
    .await
    .map_err(|e| HandlerFailure {
        error_class: "internal".into(),
        message: format!("read_first_line task failed: {e}"),
        retryable: false,
    })?
}

// ---------- raxor.agent_task executor (Pilot §7.3-7.4, §15.8-12) ----------

fn agent_failure(error_class: &str, message: impl Into<String>, retryable: bool) -> HandlerFailure {
    HandlerFailure {
        error_class: error_class.into(),
        message: message.into(),
        retryable,
    }
}

async fn set_agent_statuses(
    st: &AppState,
    run_id: &str,
    claim: &Claim,
    provider_run_id: &str,
    execution_status: &str,
    task_status: &str,
    run_status: Option<&str>,
) {
    // One run transaction: a pending gate must never be visible
    // while the run still reads "running" (or vice versa).
    let Ok(mut conn) = begin_run_txn(st, run_id).await else {
        return;
    };
    let result = async {
        exec_conn(
            st,
            &mut conn,
            "UPDATE transition_executions SET status = ? WHERE id = ?",
            &[json!(execution_status), json!(claim.execution_id)],
        )
        .await?;
        exec_conn(
            st,
            &mut conn,
            "UPDATE tasks SET status = ? WHERE id = ?",
            &[json!(task_status), json!(claim.task_id)],
        )
        .await?;
        exec_conn(
            st,
            &mut conn,
            "UPDATE runs SET status = ? WHERE id = ?",
            &[json!(task_status), json!(provider_run_id)],
        )
        .await?;
        if let Some(status) = run_status {
            // Never overwrite a durable cancel request with running.
            exec_conn(
                st,
                &mut conn,
                "UPDATE workflow_runs SET status = ? WHERE id = ? \
                 AND status NOT IN ('cancel_requested', 'cancelled', \
                                     'completed', 'failed')",
                &[json!(status), json!(run_id)],
            )
            .await?;
        }
        Ok::<(), anyhow::Error>(())
    }
    .await;
    match result {
        Ok(()) => {
            let _ = commit(&mut conn).await;
        }
        Err(_) => rollback(&mut conn).await,
    }
}

pub(crate) enum GateWait {
    Approved,
    Denied,
    Cancelled,
    TimedOut,
}

/// Wait for a durable gate decision (§12/§15.10). The gate row is
/// persisted before this wait; the decision endpoint is authoritative
/// and idempotent, and this same attempt resumes exactly once when
/// the caller answers the agent. Cancellation and the transition
/// deadline interrupt the wait.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn wait_for_gate(
    st: &AppState,
    run_id: &str,
    claim: &Claim,
    provider_run_id: &str,
    kind: &str,
    gate_id: &str,
    deadline: Instant,
    driver: Option<&crate::acp_executor::DriverContext>,
) -> GateWait {
    // Wave R4: approval/elicitation wait measured monotonic and
    // accumulated on the execution + task (separate from active
    // execution time).
    let gate_start = Instant::now();
    let outcome = wait_for_gate_inner(
        st,
        run_id,
        claim,
        provider_run_id,
        kind,
        gate_id,
        deadline,
        driver,
    )
    .await;
    let waited_ms = gate_start.elapsed().as_millis() as i64;
    for (table, id) in [
        ("transition_executions", claim.execution_id.clone()),
        ("tasks", claim.task_id.clone()),
    ] {
        let _ = crate::db::execute(
            &st.pool,
            &format!(
                "UPDATE {table} SET approval_wait_ms = \
                 COALESCE(approval_wait_ms, 0) + ? WHERE id = ?"
            ),
            &[json!(waited_ms), json!(id)],
        )
        .await;
    }
    outcome
}

#[allow(clippy::too_many_arguments)]
async fn wait_for_gate_inner(
    st: &AppState,
    run_id: &str,
    claim: &Claim,
    provider_run_id: &str,
    kind: &str,
    gate_id: &str,
    deadline: Instant,
    driver: Option<&crate::acp_executor::DriverContext>,
) -> GateWait {
    // Register with the executor adapter so inspect shows
    // WaitingGate and the decision route can wake us via
    // resume_gate. The durable gate row (persisted by the caller)
    // remains authoritative: an adapter wake-up only shortens the
    // poll, the DB decision below is what resumes the attempt.
    let mut gate_rx = driver.map(|d| d.register_gate(gate_id, kind));
    set_agent_statuses(
        st,
        run_id,
        claim,
        provider_run_id,
        "waiting_gate",
        "waiting_gate",
        Some("waiting_gate"),
    )
    .await;
    let _ = append_event_standalone(
        st,
        run_id,
        "GateRequested",
        json!({
            "kind": kind,
            "gate_id": gate_id,
            "transition_key": claim.transition.key,
            "attempt": claim.attempt,
            "provider_run_id": provider_run_id,
        }),
        Some(&claim.execution_id),
        Some(&claim.task_id),
    )
    .await;
    loop {
        if let Some(rx) = gate_rx.as_mut() {
            // Adapter wake-up (decision already persisted by the
            // route before resume_gate); fall through to the DB
            // check, which is the authoritative decision.
            let _ = rx.try_recv();
        }
        if is_cancel_requested(st, run_id).await
            || driver.map(|d| d.is_cancelled()).unwrap_or(false)
        {
            if let Some(d) = driver {
                d.clear_gate(gate_id);
            }
            return GateWait::Cancelled;
        }
        let row = if kind == "approval" {
            fetch_one(
                &st.pool,
                "SELECT status FROM approvals WHERE id = ?",
                &[json!(gate_id)],
            )
            .await
            .ok()
            .flatten()
        } else {
            fetch_one(
                &st.pool,
                "SELECT status, action FROM elicitations WHERE id = ?",
                &[json!(gate_id)],
            )
            .await
            .ok()
            .flatten()
        };
        if let Some(row) = row {
            let decided = match (kind, row["status"].as_str()) {
                ("approval", Some("approved")) => Some(GateWait::Approved),
                ("approval", Some("denied")) => Some(GateWait::Denied),
                ("approval", Some("cancelled")) => Some(GateWait::Cancelled),
                ("elicitation", Some("answered")) => {
                    if row["action"] == "accept" {
                        Some(GateWait::Approved)
                    } else {
                        Some(GateWait::Denied)
                    }
                }
                ("elicitation", Some("cancelled")) => Some(GateWait::Cancelled),
                _ => None,
            };
            if let Some(outcome) = decided {
                if let Some(d) = driver {
                    d.clear_gate(gate_id);
                }
                let label = match outcome {
                    GateWait::Approved => "approved",
                    GateWait::Denied => "denied",
                    GateWait::Cancelled => "cancelled",
                    GateWait::TimedOut => "timed_out",
                };
                let _ = append_event_standalone(
                    st,
                    run_id,
                    "GateDecided",
                    json!({
                        "kind": kind,
                        "gate_id": gate_id,
                        "decision": label,
                        "transition_key": claim.transition.key,
                        "attempt": claim.attempt,
                        "resumed_attempt": claim.attempt,
                    }),
                    Some(&claim.execution_id),
                    Some(&claim.task_id),
                )
                .await;
                if !is_cancel_requested(st, run_id).await {
                    set_agent_statuses(
                        st,
                        run_id,
                        claim,
                        provider_run_id,
                        "claimed",
                        "running",
                        Some("running"),
                    )
                    .await;
                }
                return outcome;
            }
        }
        if Instant::now() >= deadline {
            if let Some(d) = driver {
                d.clear_gate(gate_id);
            }
            return GateWait::TimedOut;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Upsert one observed ACP tool call, cross-linked to task /
/// transition / provider run (§15.9). Returns (row id, first_seen).
#[allow(clippy::too_many_arguments)]
async fn record_tool_call(
    st: &AppState,
    run_id: &str,
    claim: &Claim,
    provider_run_id: &str,
    upd: &Value,
) -> (String, bool) {
    let external = upd["toolCallId"].as_str().unwrap_or("").to_string();
    let id = format!(
        "wftool-{}",
        &sha256_hex(format!("{}:{external}", claim.task_id).as_bytes())[..32]
    );
    let existing = fetch_one(
        &st.pool,
        "SELECT id FROM tool_calls WHERE id = ?",
        &[json!(id)],
    )
    .await
    .ok()
    .flatten();
    let status = match upd["status"].as_str().unwrap_or("pending") {
        "completed" => "completed",
        "failed" => "failed",
        "in_progress" => "in_progress",
        _ => "pending",
    };
    let now = now_rfc3339();
    let name = upd["title"]
        .as_str()
        .or_else(|| upd["name"].as_str())
        .unwrap_or("tool")
        .to_string();
    let _ = crate::db::execute(
        &st.pool,
        "INSERT INTO tool_calls (id, task_id, workflow_run_id, \
         transition_execution_id, provider_run_id, tool_name, status, \
         arguments_json, result_json, external_call_id, created_at, completed_at) \
         VALUES (?,?,?,?,?,?,?,?,?,?,?,?) \
         ON CONFLICT(id) DO UPDATE SET status = excluded.status, \
           result_json = COALESCE(excluded.result_json, tool_calls.result_json), \
           completed_at = COALESCE(excluded.completed_at, tool_calls.completed_at)",
        &[
            json!(id),
            json!(claim.task_id),
            json!(run_id),
            json!(claim.execution_id),
            json!(provider_run_id),
            json!(name),
            json!(status),
            json!(upd["rawInput"].to_string()),
            if upd["content"].is_null() {
                Value::Null
            } else {
                json!(upd["content"].to_string())
            },
            json!(external),
            json!(now.clone()),
            if matches!(status, "completed" | "failed") {
                json!(now)
            } else {
                Value::Null
            },
        ],
    )
    .await;
    (id, existing.is_none())
}

/// Capture ACP diff content as a linked artifact (§15.9), mirroring
/// the chat path's artifact lake layout.
#[allow(clippy::too_many_arguments)]
async fn capture_agent_artifacts(
    st: &AppState,
    run_id: &str,
    conversation_id: &str,
    claim: &Claim,
    provider_run_id: &str,
    session_record_id: &str,
    upd: &Value,
    artifact_ids: &mut Vec<String>,
) {
    if upd["sessionUpdate"] != "tool_call_update" || upd["status"] != "completed" {
        return;
    }
    let Some(items) = upd["content"].as_array() else {
        return;
    };
    for item in items {
        if item["type"] != "diff" {
            continue;
        }
        let Some(new_text) = item["newText"].as_str() else {
            continue;
        };
        let path = item["path"].as_str().unwrap_or("artifact.txt");
        let filename = path
            .rsplit('/')
            .next()
            .unwrap_or("artifact.txt")
            .chars()
            .filter(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_'))
            .collect::<String>();
        let filename = if filename.is_empty() {
            "artifact.txt".to_string()
        } else {
            filename
        };
        let external = upd["toolCallId"].as_str().unwrap_or("");
        let id = format!(
            "wfart-{}",
            &sha256_hex(format!("{}:{external}:{path}", claim.task_id).as_bytes())[..32]
        );
        let storage_key = format!(
            "conversations/{conversation_id}/runs/{provider_run_id}/artifacts/{id}/{filename}"
        );
        let dest = st.cfg.lake_dir.join(&storage_key);
        if let Some(parent) = dest.parent() {
            if std::fs::create_dir_all(parent).is_err() {
                continue;
            }
        }
        if std::fs::write(&dest, new_text).is_err() {
            continue;
        }
        let now = now_rfc3339();
        let _ = crate::db::execute(
            &st.pool,
            "INSERT INTO artifacts (id, conversation_id, session_id, run_id, \
             workflow_run_id, task_id, transition_execution_id, name, \
             storage_key, content_hash, mime_type, byte_size, metadata_json, \
             created_at, updated_at) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) \
             ON CONFLICT(id) DO NOTHING",
            &[
                json!(id),
                json!(conversation_id),
                json!(session_record_id),
                json!(provider_run_id),
                json!(run_id),
                json!(claim.task_id),
                json!(claim.execution_id),
                json!(filename),
                json!(storage_key),
                json!(sha256_hex(new_text.as_bytes())),
                json!("text/plain"),
                json!(new_text.len() as i64),
                json!(json!({
                    "source": "workflow_agent_tool_diff",
                    "path": path,
                    "tool_call_id": external,
                })
                .to_string()),
                json!(now.clone()),
                json!(now),
            ],
        )
        .await;
        if !artifact_ids.contains(&id) {
            artifact_ids.push(id.clone());
            let _ = append_event_standalone(
                st,
                run_id,
                "ArtifactCreated",
                json!({
                    "artifact_id": id,
                    "name": filename,
                    "path": path,
                    "provider_run_id": provider_run_id,
                    "tool_call_id": external,
                }),
                Some(&claim.execution_id),
                Some(&claim.task_id),
            )
            .await;
        }
    }
}

/// Wave R2: effective subagent tool policy for an agent task.
/// `None` preserves legacy behavior (no profile/read-only/
/// allowlist declared: every ACP permission request gates as
/// before). When declared, the raxor-agent profile + allowlist
/// are policy *inputs*; RAXOR approvals remain authoritative and
/// read-only denial cannot be approved away. `read_only: false`
/// cannot widen a read-only catalog profile.
fn effective_tool_policy(
    args: &AgentTaskArgs,
) -> Result<Option<(raxor_agent::AgentProfile, Vec<String>)>, HandlerFailure> {
    if args.subagent_profile.is_none() && args.read_only.is_none() && args.tool_allowlist.is_none()
    {
        return Ok(None);
    }
    let mut profile = match &args.subagent_profile {
        Some(name) => raxor_agent::find_agent_profile(name).ok_or_else(|| {
            agent_failure(
                "validation",
                format!("unknown subagent_profile `{name}`"),
                false,
            )
        })?,
        None => raxor_agent::AgentProfile {
            name: "custom".into(),
            aliases: Vec::new(),
            purpose: "caller-declared tool policy".into(),
            tools: vec![
                "read".into(),
                "glob".into(),
                "grep".into(),
                "skill".into(),
                "bash".into(),
                "write".into(),
                "edit".into(),
                "task".into(),
                "webfetch".into(),
            ],
            model_preference: String::new(),
            read_only: false,
            system_rules: Vec::new(),
            output_format: Vec::new(),
        },
    };
    if args.read_only == Some(true) {
        profile.read_only = true;
    }
    let allowed = raxor_agent::allowed_tools_for(&profile, None, args.tool_allowlist.as_deref());
    Ok(Some((profile, allowed)))
}

/// Wave R2: `raxor.subagent_dispatch` — bounded concurrent
/// children through the raxor-agent dispatcher over the ACP
/// executor adapter. Each child is a normalized agent_task record
/// (parent_task_id = this claim's task, own session/provider run/
/// tool calls/gates), with its profile allowlist/read-only
/// boundary enforced in `execute_agent_task`. Join policy decides
/// the parent outcome; child failures are preserved in the join
/// record and parent task output either way.
async fn execute_subagent_dispatch(
    st: &AppState,
    run_id: &str,
    claim: &Claim,
    ctx: &EvalContext<'_>,
) -> Result<Value, HandlerFailure> {
    let args = &claim.transition.args;
    let run = fetch_one(
        &st.pool,
        "SELECT * FROM workflow_runs WHERE id = ?",
        &[json!(run_id)],
    )
    .await
    .map_err(|e| agent_failure("internal", e.to_string(), false))?
    .ok_or_else(|| agent_failure("internal", "workflow run vanished", false))?;
    let conversation_id = run["conversation_id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let workspace_id = run["workspace_id"].as_str().map(|s| s.to_string());
    let worktree_id = run["worktree_id"].as_str().map(|s| s.to_string());
    let join_policy =
        raxor_agent::JoinPolicy::parse(args["join_policy"].as_str().unwrap_or("all_or_nothing"))
            .ok_or_else(|| agent_failure("validation", "unknown join_policy", false))?;
    let parent_depth = args["_depth"].as_u64().unwrap_or(0) as usize;
    let limits = raxor_agent::DispatchLimits {
        task: raxor_agent::TaskLimits {
            max_depth: args["max_depth"].as_u64().unwrap_or(2) as usize,
            max_children_per_parent: args["max_children"].as_u64().unwrap_or(4) as usize,
            max_total_tasks: 64,
        },
        max_concurrent: args["max_concurrent"].as_u64().unwrap_or(4) as usize,
    };
    let children_json = args["children"].as_array().cloned().unwrap_or_default();
    if children_json.is_empty() {
        return Err(agent_failure(
            "validation",
            "subagent_dispatch requires children",
            false,
        ));
    }
    // Child claims keyed by task id for the bound driver.
    type ChildWork = (
        Claim,
        Value, // params
        std::collections::HashMap<String, Value>,
    );
    let work: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, ChildWork>>> =
        std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    let mut specs: Vec<raxor_agent::ChildSpec> = Vec::new();
    let now = now_rfc3339();
    for (i, child) in children_json.iter().enumerate() {
        let child_task_id = new_id();
        let profile_name = child["subagent_profile"]
            .as_str()
            .unwrap_or("explore")
            .to_string();
        let instruction = child["instruction"].as_str().unwrap_or("").to_string();
        let timeout_ms = child["timeout_ms"]
            .as_u64()
            .or(claim.transition.timeout_ms)
            .unwrap_or(120_000);
        let mut child_transition = claim.transition.clone();
        child_transition.handler_key = "raxor.agent_task".into();
        child_transition.timeout_ms = Some(timeout_ms);
        child_transition.args = json!({
            "profile_id": child["profile_id"].as_str()
                .or_else(|| args["profile_id"].as_str())
                .unwrap_or("default"),
            "profile_revision": child["profile_revision"].clone(),
            "instruction": instruction,
            "context_policy": child.get("context_policy")
                .cloned()
                .unwrap_or_else(|| args["context_policy"].clone()),
            "subagent_profile": profile_name,
            "task_kind": child["task_kind"].clone(),
            "delegate_target": child["delegate_target"].clone(),
            "goal_id": child["goal_id"].clone(),
            "read_only": child["read_only"].clone(),
            "tool_allowlist": child["tool_allowlist"].clone(),
            "_depth": parent_depth + 1,
        });
        if child_transition.args["profile_revision"].is_null() {
            child_transition
                .args
                .as_object_mut()
                .unwrap()
                .remove("profile_revision");
        }
        if child_transition.args["task_kind"].is_null() {
            child_transition
                .args
                .as_object_mut()
                .unwrap()
                .remove("task_kind");
        }
        if child_transition.args["read_only"].is_null() {
            child_transition
                .args
                .as_object_mut()
                .unwrap()
                .remove("read_only");
        }
        if child_transition.args["tool_allowlist"].is_null() {
            child_transition
                .args
                .as_object_mut()
                .unwrap()
                .remove("tool_allowlist");
        }
        for key in ["delegate_target", "goal_id"] {
            if child_transition.args[key].is_null() {
                child_transition.args.as_object_mut().unwrap().remove(key);
            }
        }
        if child_transition.args["context_policy"].is_null() {
            child_transition
                .args
                .as_object_mut()
                .unwrap()
                .remove("context_policy");
        }
        let child_claim = Claim {
            execution_id: claim.execution_id.clone(),
            task_id: child_task_id.clone(),
            transition: child_transition,
            consumed: Vec::new(),
            failed_inputs: Vec::new(),
            inputs: claim.inputs.clone(),
            read_inputs: claim.read_inputs.clone(),
            attempt: claim.attempt,
        };
        // Normalized child task record before any effect (§15.14).
        // Children run through execute_agent_task, so an llm-profile
        // child takes the direct LLM path; record its executor key
        // honestly from the start.
        let child_profile_id = child_claim.transition.args["profile_id"]
            .as_str()
            .unwrap_or("default")
            .to_string();
        let child_executor_key = fetch_one(
            &st.pool,
            "SELECT executor_kind FROM profiles WHERE id = ?              ORDER BY revision DESC LIMIT 1",
            &[json!(child_profile_id)],
        )
        .await
        .ok()
        .flatten()
        .and_then(|r| r["executor_kind"].as_str().map(str::to_string))
        .filter(|k| k == "llm")
        .map(|_| crate::llm::LLM_EXECUTOR_KEY)
        .unwrap_or(crate::acp_executor::ACP_EXECUTOR_KEY);
        crate::db::execute(
            &st.pool,
            "INSERT INTO tasks (id, workflow_run_id, transition_execution_id, \
             parent_task_id, kind, status, executor_key, input_json, \
             created_at, started_at, queued_at, process_epoch, \
             monotonic_start_nanos, timing_provenance, timing_quality) \
             VALUES (?,?,?,?,'agent_task','running',?,?,?,?,?,?,?,?,?)",
            &[
                json!(child_task_id),
                json!(run_id),
                json!(claim.execution_id),
                json!(claim.task_id),
                json!(child_executor_key),
                json!(json!({
                    "child_index": i,
                    "profile_id": child_profile_id,
                    "key": child["key"],
                    "subagent_profile": profile_name,
                    "instruction": instruction,
                    "join_policy": join_policy.as_str(),
                })
                .to_string()),
                json!(now.clone()),
                json!(now.clone()),
                json!(now.clone()),
                json!(process_epoch()),
                json!(monotonic_nanos()),
                json!("server_measured"),
                json!("partial_queue_unknown"),
            ],
        )
        .await
        .map_err(|e| agent_failure("internal", e.to_string(), false))?;
        work.lock().unwrap().insert(
            child_task_id.clone(),
            (child_claim, ctx.params.clone(), ctx.tokens.clone()),
        );
        let mut request =
            raxor_execution::TaskRequest::new(child_task_id.clone(), conversation_id.clone());
        request.workflow_run_id = Some(run_id.to_string());
        request.transition_execution_id = Some(claim.execution_id.clone());
        request.workspace_id = workspace_id.clone();
        request.worktree_id = worktree_id.clone();
        request.profile_id = child["profile_id"]
            .as_str()
            .or_else(|| args["profile_id"].as_str())
            .unwrap_or("default")
            .to_string();
        request.idempotency_key = format!(
            "workflow-subagent:{}:{}:{}",
            run_id, claim.execution_id, child_task_id
        );
        specs.push(raxor_agent::ChildSpec {
            task_id: child_task_id,
            profile: profile_name,
            instruction,
            workspace_id: workspace_id.clone(),
            worktree_id: worktree_id.clone(),
            tool_allowlist: child["tool_allowlist"].as_array().map(|items| {
                items
                    .iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            }),
            // Adapter deadline backstop beyond driver timeout.
            timeout_ms: Some(timeout_ms.saturating_add(15_000)),
            request,
        });
    }
    let _ = append_event_standalone(
        st,
        run_id,
        "SubagentDispatchStarted",
        json!({
            "transition_key": claim.transition.key,
            "attempt": claim.attempt,
            "join_policy": join_policy.as_str(),
            "max_concurrent": limits.max_concurrent,
            "max_depth": limits.task.max_depth,
            "child_task_ids": specs.iter().map(|s| s.task_id.clone()).collect::<Vec<_>>(),
        }),
        Some(&claim.execution_id),
        Some(&claim.task_id),
    )
    .await;
    // Bound driver: children share the server executor registry
    // (gate resume/cancel routes address them directly).
    let driver_st = st.clone();
    let driver_run = run_id.to_string();
    let driver_work = work.clone();
    let driver: crate::acp_executor::AcpDriverFn = std::sync::Arc::new(move |driver_ctx| {
        let st = driver_st.clone();
        let run_id = driver_run.clone();
        let work = driver_work.clone();
        Box::pin(async move {
            let task_id = driver_ctx.request.task_id.clone();
            let item = work.lock().unwrap().remove(&task_id);
            let Some((child_claim, params, tokens)) = item else {
                return Err(crate::acp_executor::DriverFailure::new(
                    "internal",
                    format!("no child work registered for {task_id}"),
                    false,
                ));
            };
            let eval = EvalContext {
                params: &params,
                tokens: &tokens,
            };
            execute_agent_task(&st, &run_id, &child_claim, &eval, Some(&driver_ctx))
                .await
                .map_err(|f| {
                    crate::acp_executor::DriverFailure::new(f.error_class, f.message, f.retryable)
                })
        })
    });
    let executor = std::sync::Arc::new(st.acp_executor.with_bound_driver(driver));
    let dispatcher = std::sync::Arc::new(raxor_agent::SubagentDispatcher::new(executor, limits));
    let (cancel, handle) =
        dispatcher.dispatch_cancellable(claim.task_id.clone(), parent_depth, specs, join_policy);
    // Durable workflow cancellation propagates to all children.
    let watcher_st = st.clone();
    let watcher_run = run_id.to_string();
    let watcher_cancel = cancel.clone();
    let watcher = tokio::spawn(async move {
        loop {
            if is_cancel_requested(&watcher_st, &watcher_run).await {
                watcher_cancel.cancel();
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    let joined = handle.await;
    watcher.abort();
    let (outcome, _records) = joined
        .map_err(|e| agent_failure("internal", format!("dispatch task lost: {e}"), false))?
        .map_err(|message| agent_failure("subagent_dispatch_invalid", message, false))?;
    // Settle normalized child records from the join outcome.
    for child in &outcome.children {
        let status = match child.status {
            raxor_agent::TaskState::Completed => "completed",
            raxor_agent::TaskState::Cancelled => "cancelled",
            _ => "failed",
        };
        let _ = crate::db::execute(
            &st.pool,
            "UPDATE tasks SET status = ?, output_json = ?, error_json = ?, \
             completed_at = ? WHERE id = ?",
            &[
                json!(status),
                child
                    .output
                    .as_ref()
                    .map(|o| json!(o.to_string()))
                    .unwrap_or(Value::Null),
                child
                    .error
                    .as_ref()
                    .map(|e| json!(json!({"message": e}).to_string()))
                    .unwrap_or(Value::Null),
                json!(now_rfc3339()),
                json!(child.task_id),
            ],
        )
        .await;
        finalize_task_timing(st, &child.task_id).await;
    }
    let mut output = outcome.to_json();
    output["child_task_ids"] = json!(outcome
        .children
        .iter()
        .map(|c| c.task_id.clone())
        .collect::<Vec<_>>());
    let _ = append_event_standalone(
        st,
        run_id,
        "SubagentDispatchCompleted",
        json!({
            "transition_key": claim.transition.key,
            "join_policy": join_policy.as_str(),
            "ok": outcome.ok,
            "succeeded": outcome.succeeded,
            "failed": outcome.failed,
            "cancelled": outcome.cancelled,
            "child_task_ids": output["child_task_ids"],
        }),
        Some(&claim.execution_id),
        Some(&claim.task_id),
    )
    .await;
    // Preserve the join record on the parent task even when the
    // join policy fails the transition.
    let _ = crate::db::execute(
        &st.pool,
        "UPDATE tasks SET output_json = ? WHERE id = ?",
        &[json!(output.to_string()), json!(claim.task_id)],
    )
    .await;
    if outcome.ok {
        Ok(output)
    } else if outcome.cancelled > 0 && is_cancel_requested(st, run_id).await {
        Err(agent_failure(
            "cancelled",
            "subagent dispatch cancelled",
            false,
        ))
    } else {
        Err(agent_failure(
            "subagent_join_failed",
            format!(
                "join policy {} not satisfied: {} succeeded, {} failed, {} cancelled",
                join_policy.as_str(),
                outcome.succeeded,
                outcome.failed,
                outcome.cancelled
            ),
            false,
        ))
    }
}

/// Wave R1: route one `raxor.agent_task` claim through the ACP
/// executor adapter. The adapter owns lifecycle (start idempotency,
/// cursor attach, inspect, cancel, gate parking, deadline); the
/// driver closure is the existing ACP path
/// (`execute_agent_task`), which persists gates/tool calls/
/// artifacts durably and cross-links them as before. Terminal
/// executor events map back to the handler output/failure exactly,
/// including `unknown_external_effect` and `gate_denied` classes.
async fn execute_agent_task_via_executor(
    st: &AppState,
    run_id: &str,
    claim: &Claim,
    ctx: &EvalContext<'_>,
) -> Result<Value, HandlerFailure> {
    let args = parse_agent_args(&claim.transition.args)?;
    let run = fetch_one(
        &st.pool,
        "SELECT * FROM workflow_runs WHERE id = ?",
        &[json!(run_id)],
    )
    .await
    .map_err(|e| agent_failure("internal", e.to_string(), false))?
    .ok_or_else(|| agent_failure("internal", "workflow run vanished", false))?;
    let timeout_ms = claim.transition.timeout_ms.unwrap_or(120_000);
    let mut request = raxor_execution::TaskRequest::new(
        claim.task_id.clone(),
        run["conversation_id"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
    );
    request.workflow_run_id = Some(run_id.to_string());
    request.transition_execution_id = Some(claim.execution_id.clone());
    request.depth = args.depth;
    request.profile_id = args.profile_id.clone();
    request.profile_revision = args.profile_revision;
    // Workspace binding pinned from the run, never the
    // conversation's current binding (§15.8).
    request.workspace_id = run["workspace_id"].as_str().map(|s| s.to_string());
    request.worktree_id = run["worktree_id"].as_str().map(|s| s.to_string());
    request.instruction = args.instruction.clone();
    if let Some((profile, allowed)) = effective_tool_policy(&args)? {
        request.capabilities = allowed
            .iter()
            .map(|tool| {
                format!(
                    "{}:{}",
                    raxor_agent::ToolRisk::for_tool(tool).capability(),
                    tool
                )
            })
            .collect();
        let _ = profile;
    }
    request.context_package = json!({
        "workspace_id": request.workspace_id,
        "worktree_id": request.worktree_id,
        "transition_key": claim.transition.key,
        "attempt": claim.attempt,
    });
    // Adapter deadline is a backstop beyond the driver's own
    // timeout classification (unknown-effect vs confirmed cancel).
    request.deadline_ms = Some(timeout_ms.saturating_add(15_000));
    request.idempotency_key = format!(
        "workflow-agent-task:{}:{}:{}:{}",
        run_id, claim.execution_id, claim.task_id, claim.attempt
    );
    let driver_st = st.clone();
    let driver_run = run_id.to_string();
    let driver_claim = claim.clone();
    let driver_params = ctx.params.clone();
    let driver_tokens = ctx.tokens.clone();
    let driver: crate::acp_executor::AcpDriverFn = std::sync::Arc::new(move |driver_ctx| {
        let st = driver_st.clone();
        let run_id = driver_run.clone();
        let claim = driver_claim.clone();
        let params = driver_params.clone();
        let tokens = driver_tokens.clone();
        Box::pin(async move {
            let eval = EvalContext {
                params: &params,
                tokens: &tokens,
            };
            execute_agent_task(&st, &run_id, &claim, &eval, Some(&driver_ctx))
                .await
                .map_err(|f| {
                    crate::acp_executor::DriverFailure::new(f.error_class, f.message, f.retryable)
                })
        })
    });
    let handle = st
        .acp_executor
        .start_with_driver(request, driver)
        .map_err(|e| agent_failure("internal", e.message, e.retryable))?;
    let terminal = crate::acp_executor::collect_terminal(&st.acp_executor, &handle)
        .await
        .map_err(|e| agent_failure("internal", e.message, e.retryable))?;
    match terminal.kind {
        raxor_execution::ExecutorEventKind::Completed => Ok(terminal.payload["output"].clone()),
        _ => Err(agent_failure(
            terminal.payload["error_class"]
                .as_str()
                .unwrap_or("agent_error"),
            terminal.payload["message"]
                .as_str()
                .unwrap_or("agent task failed")
                .to_string(),
            terminal.payload["retryable"].as_bool().unwrap_or(false),
        )),
    }
}

/// Dynamic expansion (§7.4) shared by the ACP and direct-LLM
/// agent_task executors: parse proposed child work from the reply
/// text and attach the validated overlay as `output._expansion`.
async fn expand_agent_output(
    st: &AppState,
    run_id: &str,
    claim: &Claim,
    run: &Value,
    args: &AgentTaskArgs,
    text: &str,
    output: &mut Value,
) -> Result<(), HandlerFailure> {
    let transition = &claim.transition;
    let children =
        parse_child_work(text).map_err(|e| agent_failure("expansion_invalid", e, false))?;
    let (pinned, existing_nodes) = {
        let revision = fetch_one(
            &st.pool,
            "SELECT definition_json FROM workflow_template_revisions WHERE id = ?",
            &[run["workflow_template_revision_id"].clone()],
        )
        .await
        .ok()
        .flatten()
        .ok_or_else(|| agent_failure("internal", "template revision vanished", false))?;
        let pinned: TemplateDefinition =
            serde_json::from_value(revision["definition_json"].clone())
                .map_err(|e| agent_failure("internal", e.to_string(), false))?;
        let overlays = fetch_all(
            &st.pool,
            "SELECT overlay_json FROM workflow_expansion_overlays \
             WHERE workflow_run_id = ?",
            &[json!(run_id)],
        )
        .await
        .unwrap_or_default();
        let existing: usize = overlays
            .iter()
            .map(|o| o["overlay_json"]["added_nodes"].as_u64().unwrap_or(0) as usize)
            .sum();
        (pinned, existing)
    };
    let union_outputs = {
        let overlays = fetch_all(
            &st.pool,
            "SELECT overlay_json FROM workflow_expansion_overlays \
             WHERE workflow_run_id = ? ORDER BY event_sequence",
            &[json!(run_id)],
        )
        .await
        .unwrap_or_default();
        let values: Vec<Value> = overlays.iter().map(|o| o["overlay_json"].clone()).collect();
        merge_definition(&pinned, &values).outputs_of(&transition.key)
    };
    let expansion_id = claim.execution_id[..8.min(claim.execution_id.len())].to_string();
    let current_handlers =
        crate::handler_registry::current_registered(st, run["owner_id"].as_str().unwrap_or(""))
            .await
            .unwrap_or_default();
    let overlay = build_expansion_overlay_with_handlers(
        &pinned,
        &transition.key,
        &union_outputs,
        &expansion_id,
        &children,
        existing_nodes,
        args.depth,
        output,
        &current_handlers,
    )
    .map_err(|errors| {
        agent_failure(
            "expansion_invalid",
            format!(
                "child work rejected: {}",
                serde_json::to_string(&errors).unwrap_or_default()
            ),
            false,
        )
    })?;
    output["_expansion"] = overlay;
    Ok(())
}

/// Direct LLM `raxor.agent_task` (docs/LLM-PROVIDERS.md): the
/// pinned profile's standalone OpenAI-compatible server answers
/// the same bounded context package the ACP path would transmit,
/// as chat messages, then the Wave A tool loop (`llm_tools`)
/// executes any requested builtin/MCP tools against the bound
/// workspace under the durable approval gate. No ACP session.
/// Cancellation (durable run cancel or executor-adapter cancel)
/// aborts the loop; the transition timeout bounds execution time
/// (approval waits excluded). Output anchors mirror the ACP
/// shape with `executor_key: "llm"`, null session ids, real
/// tool_call/approval ids, and per-turn provider-reported usage
/// (unknown stays unknown).
#[allow(clippy::too_many_arguments)]
async fn execute_llm_agent_task(
    st: &AppState,
    run_id: &str,
    claim: &Claim,
    run: &Value,
    profile: &Value,
    profile_revision: i64,
    args: &AgentTaskArgs,
    instruction: &str,
    package: &Value,
    package_hash: &str,
    driver: Option<&crate::acp_executor::DriverContext>,
) -> Result<Value, HandlerFailure> {
    let transition = &claim.transition;
    let conversation_id = run["conversation_id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    // The claim-time task row defaults to the ACP executor key;
    // correct it before any failure path can leave it misleading.
    let _ = crate::db::execute(
        &st.pool,
        "UPDATE tasks SET executor_key = ? WHERE id = ?",
        &[json!(crate::llm::LLM_EXECUTOR_KEY), json!(claim.task_id)],
    )
    .await;
    let cfg = crate::llm::LlmConfig::from_profile(profile)
        .map_err(|e| agent_failure("llm_config", e, false))?;
    crate::llm::resolve_secret_ref(cfg.api_key_secret_ref.as_deref())
        .map_err(|e| agent_failure("llm_config", e, false))?;
    let workspace_id = run["workspace_id"].as_str().map(|s| s.to_string());
    let worktree_id = run["worktree_id"].as_str().map(|s| s.to_string());
    let provider_run_id = new_id();
    let now = now_rfc3339();
    crate::db::execute(
        &st.pool,
        "INSERT INTO runs (id, conversation_id, acp_session_id, profile_id, \
         profile_revision, workspace_id, worktree_id, status, task_id, \
         workflow_run_id, branch_id, created_at, started_at) \
         VALUES (?,?,NULL,?,?,?,?, 'running',?,?,?,?,?)",
        &[
            json!(provider_run_id),
            json!(conversation_id),
            json!(args.profile_id),
            json!(profile_revision),
            workspace_id
                .clone()
                .map(|w| json!(w))
                .unwrap_or(Value::Null),
            worktree_id.clone().map(|w| json!(w)).unwrap_or(Value::Null),
            json!(claim.task_id),
            json!(run_id),
            json!(format!("workflow:{run_id}")),
            json!(now.clone()),
            json!(now),
        ],
    )
    .await
    .map_err(|e| agent_failure("internal", e.to_string(), false))?;
    let _ = crate::db::execute(
        &st.pool,
        "UPDATE tasks SET profile_id = ?, profile_revision = ?, agent_id = '', \
         session_record_id = NULL, run_id = ?, executor_key = ?, \
         context_policy_json = ?, context_package_json = ?, \
         context_package_hash = ? WHERE id = ?",
        &[
            json!(args.profile_id),
            json!(profile_revision),
            json!(provider_run_id),
            json!(crate::llm::LLM_EXECUTOR_KEY),
            json!(serde_json::to_value(&args.context_policy)
                .unwrap_or(json!({}))
                .to_string()),
            json!(package.to_string()),
            json!(package_hash),
            json!(claim.task_id),
        ],
    )
    .await;
    let _ = append_event_standalone(
        st,
        run_id,
        "AgentTaskStarted",
        json!({
            "transition_key": transition.key,
            "attempt": claim.attempt,
            "profile_id": args.profile_id,
            "profile_revision": profile_revision,
            "agent_id": "",
            "session_record_id": null,
            "acp_session_id": null,
            "provider_run_id": provider_run_id,
            "context_package_hash": package_hash,
            "executor_key": crate::llm::LLM_EXECUTOR_KEY,
            "llm_preset": cfg.preset,
            "llm_base_url": cfg.base_url,
            "llm_model": cfg.model,
            "expand": args.expand,
            "depth": args.depth,
        }),
        Some(&claim.execution_id),
        Some(&claim.task_id),
    )
    .await;

    let mut prompt_text = format!(
        "[raxor workflow agent task]\ntransition: {}\nattempt: {}\n{}\n\n\
         Bounded context package (JSON) — only these fields were transmitted:\n\
         ```json\n{}\n```",
        transition.key,
        claim.attempt,
        instruction,
        serde_json::to_string_pretty(package).unwrap_or_default()
    );
    if args.expand {
        prompt_text.push_str(
            "\n\nThis is a planning transition. Return proposed child work as \
             {\"children\":[{\"key\":...,\"handler_key\":...,\"args\":{...},\
             \"input\":{...}}]} in a ```json fence. The server validates it \
             against declared bounds before anything runs.",
        );
    }
    let mut messages: Vec<Value> = Vec::new();
    if let Some(instructions) = profile["instructions"]
        .as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        messages.push(json!({"role": "system", "content": instructions}));
    }
    messages.push(json!({"role": "user", "content": prompt_text}));

    // Effect intent -> dispatched, recorded before the request (§12).
    let _ = crate::db::execute(
        &st.pool,
        "UPDATE transition_executions SET effect_status = 'dispatched', \
         prompt_dispatched_at = ? WHERE id = ?",
        &[json!(now_rfc3339()), json!(claim.execution_id)],
    )
    .await;
    let timeout_ms = transition.timeout_ms.unwrap_or(120_000);
    // Wave A tool loop: builtin tools against the bound
    // workspace/worktree (run binding, else conversation binding),
    // MCP servers from the profile, durable approval gate via
    // wait_for_gate. The transition timeout is execution time;
    // approval waits are excluded (like script handlers).
    let mut tools_cfg = crate::llm_tools::tools_config_from_profile(profile)
        .map_err(|e| agent_failure("llm_config", e, false))?;
    // Wave B readonly dry-run policy (direct LLM only; ACP agent
    // tasks are mocked by the dry-run gate because an external
    // agent's tools cannot be constrained): builtin tools shrink
    // to read/grep/glob, MCP servers are dropped entirely (a
    // mutating MCP tool must never fire), and the tool root is
    // the sandbox snapshot.
    let dry_ctx = crate::dry_run::context_for_run(st, run_id).await;
    if let Some(ctx) = &dry_ctx {
        tools_cfg
            .builtin
            .retain(|t| matches!(t.as_str(), "read" | "grep" | "glob"));
        tools_cfg.mcp_servers.clear();
        let _ = ctx;
    }
    let root = if let Some(ctx) = &dry_ctx {
        Some(ctx.sandbox_root.clone())
    } else {
        let mut root =
            crate::llm_tools::bound_root(st, workspace_id.as_deref(), worktree_id.as_deref()).await;
        if root.is_none() {
            if let Ok(Some(conv)) = fetch_one(
                &st.pool,
                "SELECT primary_workspace_id, primary_worktree_id \
                 FROM conversations WHERE id = ?",
                &[json!(conversation_id.clone())],
            )
            .await
            {
                root = crate::llm_tools::bound_root(
                    st,
                    conv["primary_workspace_id"].as_str(),
                    conv["primary_worktree_id"].as_str(),
                )
                .await;
            }
        }
        root
    };
    let finish_provider = |status: &'static str| {
        let pool = st.pool.clone();
        let id = provider_run_id.clone();
        async move {
            let _ = crate::db::execute(
                &pool,
                "UPDATE runs SET status = ?, completed_at = ? WHERE id = ?",
                &[json!(status), json!(now_rfc3339()), json!(id)],
            )
            .await;
        }
    };
    // Steer: workflow agent_task LLM loops accept steering like
    // direct-LLM chat (registered before tool preparation).
    // Dry runs are excluded — steering would contaminate the
    // equivalence evidence; steer then falls back to queue.
    let steer_inbox = if dry_ctx.is_none() {
        Some(crate::llm_tools::register_steer(
            st,
            &conversation_id,
            &provider_run_id,
        ))
    } else {
        None
    };
    let prepared = match crate::llm_tools::prepare_tools(&tools_cfg, root, &st.cfg.sandbox).await {
        Ok(prepared) => prepared,
        Err(message) => {
            if steer_inbox.is_some() {
                crate::llm_tools::unregister_steer(st, &conversation_id, &provider_run_id);
            }
            finish_provider("failed").await;
            return Err(agent_failure("llm_config", message, false));
        }
    };
    let rules = if dry_ctx.is_some() {
        // Belt and braces beside the shrunk tool list: any
        // mutating/shell/network call that somehow appears is
        // denied, never approval-parked, in a dry run.
        json!({"readOnly": "allow", "mutating": "deny", "shell": "deny",
               "network": "deny", "extraDir": "deny"})
    } else {
        crate::llm_tools::load_approval_rules(st, profile).await
    };
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (event_tx, mut event_rx) = tokio::sync::mpsc::channel::<crate::llm_tools::LoopEvent>(256);
    let loop_ctx = crate::llm_tools::LoopContext {
        st: st.clone(),
        cfg: cfg.clone(),
        tools_cfg: tools_cfg.clone(),
        prepared,
        gate: crate::llm_tools::GateContext {
            owner_id: None,
            conversation_id: conversation_id.clone(),
            run_id: provider_run_id.clone(),
            workspace_id: workspace_id.clone(),
            worktree_id: worktree_id.clone(),
            rules,
            workflow: Some(crate::llm_tools::WorkflowGate {
                workflow_run_id: run_id.to_string(),
                task_id: claim.task_id.clone(),
                transition_execution_id: claim.execution_id.clone(),
                claim: claim.clone(),
                driver: driver.cloned(),
            }),
        },
        deadline: Instant::now() + Duration::from_millis(timeout_ms),
        deadline_label: format!("workflow transition timeout ({timeout_ms}ms)"),
        cancel: cancel.clone(),
        steer: steer_inbox.clone(),
    };
    let mut loop_handle = tokio::spawn(crate::llm_tools::run_loop(loop_ctx, messages, event_tx));
    let mut text = String::new();
    let mut parts: Vec<Value> = Vec::new();
    let outcome = loop {
        tokio::select! {
            event = event_rx.recv() => {
                match event {
                    Some(crate::llm_tools::LoopEvent::Delta(delta)) => {
                        // New narration round after a tool
                        // boundary: paragraph break, never
                        // "...together.The missing..." (LI
                        // 2026-12-29).
                        let delta = if parts.last().is_some_and(|p| p["type"] != "text")
                            && !text.trim().is_empty()
                            && !text.ends_with("\n\n")
                            && !delta.starts_with("\n\n")
                        {
                            format!("\n\n{}", delta.trim_start_matches([' ', '\t']))
                        } else {
                            delta
                        };
                        text.push_str(&delta);
                        if let Some(last) = parts.last_mut() {
                            if last["type"] == "text" {
                                let prev = last["text"].as_str().unwrap_or("").to_string();
                                last["text"] = json!(format!("{prev}{delta}"));
                                continue;
                            }
                        }
                        parts.push(json!({"type": "text", "text": delta}));
                    }
                    Some(crate::llm_tools::LoopEvent::Reasoning(delta)) => {
                        if let Some(last) = parts.last_mut() {
                            if last["type"] == "reasoning" {
                                let prev = last["text"].as_str().unwrap_or("").to_string();
                                last["text"] = json!(format!("{prev}{delta}"));
                                continue;
                            }
                        }
                        parts.push(json!({"type": "reasoning", "text": delta}));
                    }
                    Some(crate::llm_tools::LoopEvent::ToolStarted { call_id, name, args, effect }) => {
                        let kind = match effect {
                            crate::llm_tools::EffectClass::ReadOnly => "read",
                            crate::llm_tools::EffectClass::Mutating => "edit",
                            crate::llm_tools::EffectClass::Shell => "execute",
                        };
                        let part_args = json!({"title": name, "kind": kind,
                            "status": "in_progress", "input": args});
                        parts.push(json!({"type": "tool-call", "toolCallId": call_id,
                            "toolName": name, "args": part_args,
                            "argsText": part_args.to_string()}));
                        let _ = append_event_standalone(
                            st, run_id, "ToolCallObserved",
                            json!({"external_call_id": call_id, "title": name,
                                   "status": "in_progress",
                                   "provider_run_id": provider_run_id,
                                   "executor_key": crate::llm::LLM_EXECUTOR_KEY}),
                            Some(&claim.execution_id), Some(&claim.task_id)).await;
                    }
                    Some(crate::llm_tools::LoopEvent::ToolFinished { call_id, name, content, is_error, .. }) => {
                        if let Some(part) = parts.iter_mut().find(|p| {
                            p["type"] == "tool-call" && p["toolCallId"] == call_id.as_str()
                        }) {
                            part["result"] = json!(content);
                            if part["args"].is_object() {
                                part["args"]["status"] =
                                    json!(if is_error { "failed" } else { "completed" });
                                part["argsText"] = json!(part["args"].to_string());
                            }
                            if is_error {
                                part["isError"] = json!(true);
                            }
                        }
                        let _ = append_event_standalone(
                            st, run_id, "ToolCallUpdated",
                            json!({"external_call_id": call_id, "title": name,
                                   "status": if is_error { "failed" } else { "completed" },
                                   "provider_run_id": provider_run_id,
                                   "executor_key": crate::llm::LLM_EXECUTOR_KEY}),
                            Some(&claim.execution_id), Some(&claim.task_id)).await;
                    }
                    Some(crate::llm_tools::LoopEvent::TurnUsage { turn, usage, model }) => {
                        crate::llm::record_llm_usage_ordered(
                            &st.pool,
                            run["owner_id"].as_str(),
                            &cfg,
                            usage,
                            model.as_deref(),
                            crate::llm::LlmUsageLinks {
                                task_id: Some(claim.task_id.clone()),
                                run_id: Some(provider_run_id.clone()),
                                workflow_run_id: Some(run_id.to_string()),
                                workflow_template_id: run["workflow_template_id"]
                                    .as_str().map(str::to_string),
                                conversation_id: Some(conversation_id.clone()),
                            },
                            turn as u64,
                        )
                        .await;
                    }
                    Some(crate::llm_tools::LoopEvent::Compaction {
                        detail, summary, method, before_chars, after_chars,
                        messages_compacted,
                    }) => {
                        parts.push(json!({"type": "data", "name": "raxor.compaction",
                                          "data": {"detail": detail, "summary": summary,
                                                   "method": method,
                                                   "beforeChars": before_chars,
                                                   "afterChars": after_chars,
                                                   "messagesCompacted": messages_compacted}}));
                        let _ = append_event_standalone(
                            st, run_id, "ContextCompacted",
                            json!({"detail": detail, "method": method,
                                   "before_chars": before_chars,
                                   "after_chars": after_chars,
                                   "messages_compacted": messages_compacted,
                                   "provider_run_id": provider_run_id,
                                   "executor_key": crate::llm::LLM_EXECUTOR_KEY}),
                            Some(&claim.execution_id), Some(&claim.task_id)).await;
                    }
                    Some(crate::llm_tools::LoopEvent::ApprovalAutoGranted {
                        capability, tool_name, target_path,
                    }) => {
                        let _ = append_event_standalone(
                            st, run_id, "GateAutoGranted",
                            json!({"capability": capability, "tool_name": tool_name,
                                   "target_path": target_path,
                                   "provider_run_id": provider_run_id}),
                            Some(&claim.execution_id), Some(&claim.task_id)).await;
                    }
                    Some(crate::llm_tools::LoopEvent::SteerApplied {
                        id: _id, text: steer_text, turn,
                    }) => {
                        parts.push(json!({"type": "data",
                            "name": "raxor.steer",
                            "data": {"applied": true,
                                     "text": steer_text,
                                     "turn": turn}}));
                    }
                    Some(_) => {} // approval requested/decided: wait_for_gate events cover it
                    None => {
                        match (&mut loop_handle).await {
                            Ok(result) => break result,
                            Err(e) => break Err(crate::llm_tools::LoopError::Provider(
                                format!("llm tool loop task failed: {e}"))),
                        }
                    }
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(50)) => {
                if (is_cancel_requested(st, run_id).await
                    || driver.map(|d| d.is_cancelled()).unwrap_or(false))
                    && !cancel.swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                        let _ = append_event_standalone(
                            st, run_id, "CancellationPropagated",
                            json!({"transition_key": transition.key,
                                "provider_run_id": provider_run_id,
                                "executor_key": crate::llm::LLM_EXECUTOR_KEY}),
                            Some(&claim.execution_id), Some(&claim.task_id)).await;
                }
            }
        }
    };
    if steer_inbox.is_some() {
        crate::llm_tools::unregister_steer(st, &conversation_id, &provider_run_id);
    }
    let done = match outcome {
        Ok(done) => done,
        Err(error) => {
            if matches!(error, crate::llm_tools::LoopError::Timeout(_)) {
                let _ = append_event_standalone(
                    st,
                    run_id,
                    "TaskTimedOut",
                    json!({"transition_key": transition.key,
                        "timeout_ms": timeout_ms,
                        "provider_run_id": provider_run_id,
                        "executor_key": crate::llm::LLM_EXECUTOR_KEY}),
                    Some(&claim.execution_id),
                    Some(&claim.task_id),
                )
                .await;
            }
            finish_provider(if error.error_class() == "cancelled" {
                "cancelled"
            } else {
                "failed"
            })
            .await;
            return Err(agent_failure(
                error.error_class(),
                error.message(),
                error.retryable(),
            ));
        }
    };
    let usage = done.usage;
    let finish_reason = done.finish_reason.clone();
    let usage_json = json!({
        "input_tokens": usage.and_then(|u| u.input_tokens),
        "output_tokens": usage.and_then(|u| u.output_tokens),
        "cached_tokens": usage.and_then(|u| u.cached_tokens),
    });
    let mut output = json!({
        "text": text,
        "stop_reason": finish_reason.clone().unwrap_or_else(|| "stop".into()),
        "finish_reason": finish_reason,
        "provider_run_id": provider_run_id,
        "session_record_id": null,
        "acp_session_id": null,
        "profile_id": args.profile_id,
        "profile_revision": profile_revision,
        "agent_id": "",
        "llm_preset": cfg.preset,
        "llm_base_url": cfg.base_url,
        "llm_model": cfg.model,
        "tool_call_ids": done.tool_call_row_ids,
        "artifact_ids": [],
        "approval_ids": done.approval_ids,
        "elicitation_ids": [],
        "context_package_hash": package_hash,
        "executor_key": crate::llm::LLM_EXECUTOR_KEY,
        "session_setup": null,
        "session_resumed": false,
        "gate_denied": false,
        "usage": usage_json,
        "llm_turns": done.turns,
        "llm_tool_calls": done.tool_records,
        "llm_compactions": done.compactions,
    });
    if args.expand {
        expand_agent_output(st, run_id, claim, run, args, &text, &mut output).await?;
    }
    // Persist the provider result before transition completion (§12)
    // and anchor the assistant message like the ACP path.
    let _ = crate::db::execute(
        &st.pool,
        "UPDATE tasks SET output_json = ? WHERE id = ?",
        &[json!(output.to_string()), json!(claim.task_id)],
    )
    .await;
    finish_provider("completed").await;
    let message_id = format!("wfmsg-{}", &sha256_hex(claim.task_id.as_bytes())[..32]);
    let _ = crate::db::execute(
        &st.pool,
        "INSERT INTO messages (id, conversation_id, run_id, role, \
         content_json, parts_json, sequence, branch_id, created_at) \
         VALUES (?,?,?,'assistant',?,?,\
           (SELECT COALESCE(MAX(sequence),0)+1 FROM messages WHERE conversation_id = ?),\
           ?,?) ON CONFLICT(id) DO NOTHING",
        &[
            json!(message_id),
            json!(conversation_id),
            json!(provider_run_id),
            json!(json!({
                "text": text,
                "workflow_run_id": run_id,
                "task_id": claim.task_id,
                "transition_execution_id": claim.execution_id,
                "transition_key": transition.key,
            })
            .to_string()),
            json!(if parts.is_empty() {
                json!([{"type": "text", "text": text}]).to_string()
            } else {
                Value::Array(parts.clone()).to_string()
            }),
            json!(conversation_id),
            json!(format!("workflow:{run_id}")),
            json!(now_rfc3339()),
        ],
    )
    .await;
    Ok(output)
}

async fn execute_agent_task(
    st: &AppState,
    run_id: &str,
    claim: &Claim,
    ctx: &EvalContext<'_>,
    driver: Option<&crate::acp_executor::DriverContext>,
) -> Result<Value, HandlerFailure> {
    let transition = &claim.transition;
    let mut args = parse_agent_args(&transition.args)?;
    // RSI Auto routing (profile_id="auto" only; an explicit
    // profile is manual selection and always wins): bottleneck
    // kinds (extraction/script/review/…) go to an available ACP
    // profile (copilot/opencode/antigravity, UCB-ranked, quota-
    // cooled excluded), media/light kinds to a local LLM
    // profile. Decision evidence is stored on the task row and
    // flows into the leaf metric (_raxor_route).
    if args.profile_id == "auto" {
        let task_kind = args
            .task_kind
            .as_deref()
            .map(raxor_workflow::rsi::normalize_task_kind)
            .unwrap_or_else(|| {
                raxor_workflow::rsi::classify_task_kind(&args.instruction).to_string()
            });
        let profiles = fetch_all(
            &st.pool,
            "SELECT * FROM profiles WHERE revision = \
             (SELECT MAX(revision) FROM profiles p2 WHERE p2.id = profiles.id) \
             AND status = 'active'",
            &[],
        )
        .await
        .unwrap_or_default();
        let cooled = crate::rsi::cooled_profiles();
        let available_acp = crate::acp_proxy::available_acp_providers(st).await;
        // ACP profiles whose agent is actually available.
        let acp_profiles: Vec<&Value> = profiles
            .iter()
            .filter(|p| {
                p["executor_kind"].as_str() != Some("llm")
                    && p["executor_kind"].as_str() != Some("workflow")
                    && available_acp
                        .iter()
                        .any(|a| Some(a.as_str()) == p["agent_id"].as_str())
                    && !cooled.iter().any(|c| Some(c.as_str()) == p["id"].as_str())
            })
            .collect();
        let acp_ids: Vec<String> = acp_profiles
            .iter()
            .filter_map(|p| p["agent_id"].as_str().map(str::to_string))
            .collect();
        let declared_dims: Option<raxor_workflow::rsi::TaskDimensions> = args
            .dimensions
            .as_ref()
            .and_then(|v| serde_json::from_value(v.clone()).ok());
        let mut decision = match &declared_dims {
            Some(dims) => crate::telemetry::routing_decision_dims(st, dims, &acp_ids).await,
            None => {
                crate::telemetry::routing_decision(
                    st,
                    &args.instruction,
                    Some(&task_kind),
                    &acp_ids,
                )
                .await
            }
        };
        if args.delegate_target.as_deref() == Some("local") {
            decision.target = "local".into();
            decision.provider_id = None;
            decision.assignment = None;
            decision.assignment_key = None;
            decision.reason = "delegate_target=local (explicit)".into();
        } else if args.delegate_target.as_deref() == Some("acp")
            && decision.provider_id.is_none()
            && !raxor_workflow::rsi::LOCAL_ONLY_KINDS.contains(&task_kind.as_str())
            && !acp_ids.is_empty()
        {
            // Explicit ACP: first measured-available ACP profile
            // agent (acp_ids is discovery-filtered, never catalog).
            decision.target = "acp".into();
            decision.provider_id = acp_ids.first().cloned();
            decision.assignment = decision
                .provider_id
                .as_ref()
                .map(|id| raxor_workflow::rsi::AssignmentTarget::new("acp", id, None, None, None));
            decision.assignment_key = decision.assignment.as_ref().map(|a| a.key());
            decision.reason = "delegate_target=acp (explicit)".into();
        }
        // No assignable ACP assignment -> local profile fallback;
        // an unavailable provider is never executed.
        let chosen: Option<&Value> = if decision.target == "acp" && decision.provider_id.is_some() {
            acp_profiles
                .iter()
                .find(|p| p["agent_id"].as_str() == decision.provider_id.as_deref())
                .copied()
        } else {
            // Local LLM first (weakest adequate), else any LLM,
            // else any non-workflow profile as last resort.
            profiles
                .iter()
                .filter(|p| p["executor_kind"].as_str() == Some("llm"))
                .min_by_key(|p| crate::bridge::profile_strength(p))
                .or_else(|| {
                    profiles
                        .iter()
                        .find(|p| p["executor_kind"].as_str() != Some("workflow"))
                })
        };
        let Some(chosen) = chosen else {
            return Err(agent_failure(
                "profile_not_found",
                "profile_id=auto but no usable ACP or LLM profile is configured",
                false,
            ));
        };
        let chosen_id = chosen["id"].as_str().unwrap_or_default().to_string();
        let provider_kind = if chosen["executor_kind"].as_str() == Some("llm") {
            "llm"
        } else {
            "acp"
        };
        let route = json!({
            "task_kind": task_kind,
            "target": decision.target,
            "provider_kind": provider_kind,
            "provider_id": decision.provider_id.clone().unwrap_or_else(|| {
                chosen["agent_id"].as_str().unwrap_or("local").to_string()
            }),
            "profile_id": chosen_id,
            "goal_id": args.goal_id,
            "reason": decision.reason,
            "evidence": decision.evidence,
            "bucket_key": decision.bucket_key,
            "dimensions": decision.dimensions,
            "matched_rule": decision.matched_rule,
            "decided_by": decision.decided_by,
            "assignment": decision.assignment,
            "assignment_key": decision.assignment_key,
            "eligible_assignments": decision.eligible_assignments,
            "excluded": decision.excluded,
        });
        // Persist route evidence on the task row for the leaf
        // metric; failure here never blocks execution.
        if let Ok(Some(task_row)) = fetch_one(
            &st.pool,
            "SELECT input_json FROM tasks WHERE id = ?",
            &[json!(claim.task_id)],
        )
        .await
        {
            let mut input = task_row["input_json"].clone();
            if let Some(obj) = input.as_object_mut() {
                obj.insert("_raxor_route".into(), route);
                let _ = crate::db::execute(
                    &st.pool,
                    "UPDATE tasks SET input_json = ? WHERE id = ?",
                    &[json!(input.to_string()), json!(claim.task_id)],
                )
                .await;
            }
        }
        args.profile_id = chosen_id;
        args.profile_revision = None;
    }
    let tool_policy = effective_tool_policy(&args)?;
    let run = fetch_one(
        &st.pool,
        "SELECT * FROM workflow_runs WHERE id = ?",
        &[json!(run_id)],
    )
    .await
    .map_err(|e| agent_failure("internal", e.to_string(), false))?
    .ok_or_else(|| agent_failure("internal", "workflow run vanished", false))?;
    let conversation_id = run["conversation_id"]
        .as_str()
        .unwrap_or_default()
        .to_string();

    // Pin the exact profile revision (§15.8): declared revision, or
    // latest at claim time, recorded on task + provider run so a
    // later profile edit never moves this attempt. Wave B: a dry
    // run's pinned input already resolved the revision at capture
    // time; that pin wins over "latest at claim time".
    let dry_profile_revision =
        crate::dry_run::pinned_profile_revision(st, run_id, &transition.key).await;
    let profile = match args.profile_revision.or(dry_profile_revision) {
        Some(rev) => {
            fetch_one(
                &st.pool,
                "SELECT * FROM profiles WHERE id = ? AND revision = ?",
                &[json!(args.profile_id), json!(rev)],
            )
            .await
        }
        None => {
            fetch_one(
                &st.pool,
                "SELECT * FROM profiles WHERE id = ? ORDER BY revision DESC LIMIT 1",
                &[json!(args.profile_id)],
            )
            .await
        }
    }
    .map_err(|e| agent_failure("internal", e.to_string(), false))?
    .ok_or_else(|| {
        agent_failure(
            "profile_not_found",
            format!(
                "profile {} revision {:?} not found",
                args.profile_id, args.profile_revision
            ),
            false,
        )
    })?;
    let profile_revision = profile["revision"].as_i64().unwrap_or(1);
    // Direct LLM profiles (docs/LLM-PROVIDERS.md) have no ACP
    // agent: skip the agent lookup and delegate after the bounded
    // context package is built, so both executors transmit exactly
    // the declared package and nothing else.
    let is_llm = profile["executor_kind"].as_str() == Some("llm");
    let agent_id = if is_llm {
        String::new()
    } else {
        profile["agent_id"].as_str().unwrap_or("fake").to_string()
    };
    let agent = if is_llm {
        json!({})
    } else {
        let agent = fetch_one(
            &st.pool,
            "SELECT * FROM agents WHERE id = ?",
            &[json!(agent_id)],
        )
        .await
        .map_err(|e| agent_failure("internal", e.to_string(), false))?
        .ok_or_else(|| {
            agent_failure(
                "profile_not_found",
                format!("agent {agent_id} for profile {} not found", args.profile_id),
                false,
            )
        })?;
        if agent["enabled"].as_i64() == Some(0) {
            return Err(agent_failure(
                "profile_not_found",
                format!("agent {agent_id} is disabled"),
                false,
            ));
        }
        agent
    };

    // Explicit bounded context package (§15.8): only declared params
    // and token places, plus explicitly bounded history if declared.
    let policy = &args.context_policy;
    let selected_params = select_params(policy, ctx.params);
    let token_places: Vec<String> = match &policy.include_tokens {
        Some(places) => places.clone(),
        None => claim.inputs.iter().map(|(p, _)| p.clone()).collect(),
    };
    let mut selected_tokens = Map::new();
    for place in &token_places {
        let payload = claim
            .inputs
            .iter()
            .chain(claim.read_inputs.iter())
            .find(|(p, _)| p == place)
            .map(|(_, v)| v.clone());
        let payload = match payload {
            Some(v) => v,
            None => fetch_one(
                &st.pool,
                "SELECT payload_json FROM workflow_tokens \
                 WHERE workflow_run_id = ? AND place_key = ? \
                 ORDER BY created_at DESC LIMIT 1",
                &[json!(run_id), json!(place)],
            )
            .await
            .ok()
            .flatten()
            .map(|t| t["payload_json"].clone())
            .unwrap_or(Value::Null),
        };
        selected_tokens.insert(place.clone(), payload);
    }
    let mut history: Vec<Value> = Vec::new();
    if policy.history_mode() == "recent_messages" {
        let limit = policy.history_max_messages() as i64;
        if let Ok(rows) = fetch_all(
            &st.pool,
            "SELECT role, content_json FROM messages \
             WHERE conversation_id = ? ORDER BY sequence DESC LIMIT ?",
            &[json!(conversation_id), json!(limit)],
        )
        .await
        {
            history = rows
                .iter()
                .rev()
                .map(|m| {
                    let text = m["content_json"]["text"].as_str().unwrap_or("");
                    json!({
                        "role": m["role"],
                        "text": text.chars().take(2000).collect::<String>(),
                    })
                })
                .collect();
        }
    }
    let instruction = if args.instruction.is_empty() {
        format!(
            "Execute workflow transition {} and report the result.",
            transition.key
        )
    } else {
        args.instruction.clone()
    };
    let history_seeded = !history.is_empty();
    let (package, package_hash) = build_context_package(
        run_id,
        &transition.key,
        claim.attempt,
        &instruction,
        policy,
        selected_params,
        Value::Object(selected_tokens),
        history,
    )?;
    if is_llm {
        return execute_llm_agent_task(
            st,
            run_id,
            claim,
            &run,
            &profile,
            profile_revision,
            &args,
            &instruction,
            &package,
            &package_hash,
            driver,
        )
        .await;
    }

    // Session record + provider run, cross-linked before any effect
    // (§7.3): child task row and provider `runs` row carry task_id +
    // workflow_run_id; parent_run_id is never overloaded.
    let workspace_id = run["workspace_id"].as_str().map(|s| s.to_string());
    let worktree_id = run["worktree_id"].as_str().map(|s| s.to_string());
    let cwd = if let Some(wt) = &worktree_id {
        fetch_one(
            &st.pool,
            "SELECT root_path FROM workspace_worktrees WHERE id = ?",
            &[json!(wt)],
        )
        .await
        .ok()
        .flatten()
        .and_then(|r| r["root_path"].as_str().map(|s| s.to_string()))
    } else if let Some(ws) = &workspace_id {
        fetch_one(
            &st.pool,
            "SELECT root_path FROM workspaces WHERE id = ?",
            &[json!(ws)],
        )
        .await
        .ok()
        .flatten()
        .and_then(|r| r["root_path"].as_str().map(|s| s.to_string()))
    } else {
        None
    };
    let cwd = match cwd {
        Some(c) => c,
        None => {
            let conv = fetch_one(
                &st.pool,
                "SELECT * FROM conversations WHERE id = ?",
                &[json!(conversation_id)],
            )
            .await
            .ok()
            .flatten();
            crate::bridge::desired_cwd(st, conv.as_ref()).await
        }
    };
    let session_record_id = new_id();
    let provider_run_id = new_id();
    let now = now_rfc3339();
    crate::db::execute(
        &st.pool,
        "INSERT INTO acp_sessions (id, conversation_id, agent_id, transport, \
         status, cwd, workspace_id, state_json, branch_id, created_at, updated_at) \
         VALUES (?,?,?,?, 'new',?,?, '{}',?,?,?)",
        &[
            json!(session_record_id),
            json!(conversation_id),
            json!(agent_id),
            agent["transport"].clone(),
            json!(cwd),
            workspace_id
                .clone()
                .map(|w| json!(w))
                .unwrap_or(Value::Null),
            json!(format!("workflow:{run_id}")),
            json!(now.clone()),
            json!(now.clone()),
        ],
    )
    .await
    .map_err(|e| agent_failure("internal", e.to_string(), false))?;
    crate::db::execute(
        &st.pool,
        "INSERT INTO runs (id, conversation_id, acp_session_id, profile_id, \
         profile_revision, workspace_id, worktree_id, status, task_id, \
         workflow_run_id, branch_id, created_at, started_at) \
         VALUES (?,?,?,?,?,?,?,'running',?,?,?,?,?)",
        &[
            json!(provider_run_id),
            json!(conversation_id),
            json!(session_record_id),
            json!(args.profile_id),
            json!(profile_revision),
            workspace_id
                .clone()
                .map(|w| json!(w))
                .unwrap_or(Value::Null),
            worktree_id.clone().map(|w| json!(w)).unwrap_or(Value::Null),
            json!(claim.task_id),
            json!(run_id),
            json!(format!("workflow:{run_id}")),
            json!(now.clone()),
            json!(now.clone()),
        ],
    )
    .await
    .map_err(|e| agent_failure("internal", e.to_string(), false))?;
    let _ = crate::db::execute(
        &st.pool,
        "UPDATE tasks SET profile_id = ?, profile_revision = ?, agent_id = ?, \
         session_record_id = ?, run_id = ?, context_policy_json = ?, \
         context_package_json = ?, context_package_hash = ? WHERE id = ?",
        &[
            json!(args.profile_id),
            json!(profile_revision),
            json!(agent_id),
            json!(session_record_id),
            json!(provider_run_id),
            json!(serde_json::to_value(policy)
                .unwrap_or(json!({}))
                .to_string()),
            json!(package.to_string()),
            json!(package_hash),
            json!(claim.task_id),
        ],
    )
    .await;

    let handle = match crate::bridge::ensure_session_with_cwd(
        st,
        &session_record_id,
        Some(&cwd),
        Some(workspace_id.as_deref()),
    )
    .await
    {
        Ok(h) => h,
        Err(e) => {
            // No prompt was dispatched: proven no external effect.
            let _ = crate::db::execute(
                &st.pool,
                "UPDATE runs SET status = 'failed', completed_at = ? WHERE id = ?",
                &[json!(now_rfc3339()), json!(provider_run_id)],
            )
            .await;
            return Err(agent_failure(
                "transport_closed_before_dispatch",
                format!("ACP session setup failed before prompt dispatch: {e}"),
                true,
            ));
        }
    };
    let acp_session_id = handle
        .acp_session_id
        .lock()
        .await
        .clone()
        .unwrap_or_default();
    // R1 session labelling: a workflow attempt always creates a
    // fresh session record, so unless the agent genuinely
    // reattached via resume/load this is a new session — labelled
    // history-seeded when bounded history was transmitted, never
    // presented as a resumed provider session.
    let negotiated_setup = handle.negotiation.lock().await["sessionSetup"]
        .as_str()
        .unwrap_or("new")
        .to_string();
    let session_label = crate::acp_executor::label_session_setup(&negotiated_setup, history_seeded);
    if let Some(d) = driver {
        d.bind_session(
            &session_record_id,
            &acp_session_id,
            session_label,
            workspace_id.as_deref(),
            worktree_id.as_deref(),
        );
    }
    let _ = append_event_standalone(
        st,
        run_id,
        "AgentTaskStarted",
        json!({
            "transition_key": transition.key,
            "attempt": claim.attempt,
            "profile_id": args.profile_id,
            "profile_revision": profile_revision,
            "agent_id": agent_id,
            "session_record_id": session_record_id,
            "acp_session_id": acp_session_id,
            "provider_run_id": provider_run_id,
            "context_policy": serde_json::to_value(policy).unwrap_or(json!({})),
            "context_package_hash": package_hash,
            "executor_key": crate::acp_executor::ACP_EXECUTOR_KEY,
            "session_setup": session_label.as_str(),
            "session_resumed": session_label.is_resume(),
            "expand": args.expand,
            "depth": args.depth,
            "subagent_profile": tool_policy.as_ref().map(|(p, _)| p.name.clone()),
            "read_only": tool_policy.as_ref().map(|(p, _)| p.read_only),
            "tool_allowlist": tool_policy.as_ref().map(|(_, a)| a.clone()),
        }),
        Some(&claim.execution_id),
        Some(&claim.task_id),
    )
    .await;

    let mut prompt_text = format!(
        "[raxor workflow agent task]\ntransition: {}\nattempt: {}\n{}\n\n\
         Bounded context package (JSON) — only these fields were transmitted:\n\
         ```json\n{}\n```",
        transition.key,
        claim.attempt,
        instruction,
        serde_json::to_string_pretty(&package).unwrap_or_default()
    );
    if args.expand {
        prompt_text.push_str(
            "\n\nThis is a planning transition. Return proposed child work as \
             {\"children\":[{\"key\":...,\"handler_key\":...,\"args\":{...},\
             \"input\":{...}}]} in a ```json fence. The server validates it \
             against declared bounds before anything runs.",
        );
    }
    let timeout_ms = transition.timeout_ms.unwrap_or(120_000);
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);

    // Effect intent -> dispatched, recorded before the prompt (§12).
    let _ = crate::db::execute(
        &st.pool,
        "UPDATE transition_executions SET effect_status = 'dispatched', \
         prompt_dispatched_at = ? WHERE id = ?",
        &[json!(now_rfc3339()), json!(claim.execution_id)],
    )
    .await;
    let mut events_rx = handle.events.subscribe();
    let (done_tx, mut done_rx) = tokio::sync::oneshot::channel::<anyhow::Result<Value>>();
    {
        let h = handle.clone();
        let session = acp_session_id.clone();
        tokio::spawn(async move {
            let r = h
                .request(
                    "session/prompt",
                    json!({
                        "sessionId": session,
                        "prompt": [{"type": "text", "text": prompt_text}],
                    }),
                )
                .await;
            let _ = done_tx.send(r);
        });
    }

    let mut text = String::new();
    let mut tool_call_ids: Vec<String> = Vec::new();
    let mut artifact_ids: Vec<String> = Vec::new();
    let mut approval_ids: Vec<String> = Vec::new();
    let mut elicitation_ids: Vec<String> = Vec::new();
    let mut tool_started = false;
    let mut gate_denied = false;
    let mut cancel_sent = false;
    let mut cancel_deadline: Option<Instant> = None;
    let mut timed_out = false;
    let mut timeout_deadline: Option<Instant> = None;
    let mut responded: HashSet<String> = HashSet::new();
    let mut prompt_result: Option<anyhow::Result<Value>> = None;

    'prompt: loop {
        tokio::select! {
            ev = events_rx.recv() => {
                let Ok(msg) = ev else { break 'prompt };
                let method = msg["method"].as_str().unwrap_or("").to_string();
                if method == "session/update" {
                    let upd = msg["params"]["update"].clone();
                    match upd["sessionUpdate"].as_str().unwrap_or("") {
                        "agent_message_chunk" => {
                            if let Some(chunk) = upd["content"]["text"].as_str() {
                                text.push_str(chunk);
                            }
                        }
                        "tool_call" | "tool_call_update" => {
                            tool_started = true;
                            let (tool_id, first) = record_tool_call(
                                st, run_id, claim, &provider_run_id, &upd).await;
                            if !tool_call_ids.contains(&tool_id) {
                                tool_call_ids.push(tool_id.clone());
                            }
                            if let Some(d) = driver {
                                d.emit(
                                    if matches!(upd["status"].as_str(),
                                        Some("completed") | Some("failed")) {
                                        raxor_execution::ExecutorEventKind::ToolResult
                                    } else {
                                        raxor_execution::ExecutorEventKind::ToolCall
                                    },
                                    json!({
                                        "tool_call_id": tool_id,
                                        "external_call_id": upd["toolCallId"],
                                        "title": upd["title"],
                                        "status": upd["status"],
                                    }),
                                );
                            }
                            if first
                                || matches!(upd["status"].as_str(),
                                    Some("completed") | Some("failed"))
                            {
                                let _ = append_event_standalone(
                                    st, run_id,
                                    if first { "ToolCallObserved" } else { "ToolCallUpdated" },
                                    json!({
                                        "tool_call_id": tool_id,
                                        "external_call_id": upd["toolCallId"],
                                        "title": upd["title"],
                                        "status": upd["status"],
                                        "provider_run_id": provider_run_id,
                                    }),
                                    Some(&claim.execution_id),
                                    Some(&claim.task_id),
                                ).await;
                            }
                            capture_agent_artifacts(
                                st, run_id, &conversation_id, claim,
                                &provider_run_id, &session_record_id, &upd,
                                &mut artifact_ids).await;
                            // R2: a mutating tool that completed
                            // without a permission gate under a
                            // denying policy is a violation: record
                            // it and cancel the session. (Pending
                            // calls are denied at the gate below.)
                            if upd["status"] == "completed"
                                && upd["kind"].as_str().map(|k| !k.is_empty()).unwrap_or(false)
                            {
                                if let Some((profile, allowed)) = &tool_policy {
                                    let tool_name = raxor_agent::tool_name_for_acp(
                                        upd["kind"].as_str().unwrap_or(""),
                                        upd["title"].as_str().unwrap_or(""),
                                    );
                                    if let Err(message) = raxor_agent::authorize_tool(
                                        profile,
                                        allowed,
                                        &tool_name,
                                        &raxor_agent::ToolPolicy::default(),
                                        None,
                                    ) {
                                        if !message.starts_with("approval required") {
                                            gate_denied = true;
                                            let _ = append_event_standalone(
                                                st, run_id, "ToolPolicyViolation",
                                                json!({"tool_call_id": tool_id,
                                                    "tool_name": tool_name,
                                                    "profile": profile.name,
                                                    "message": message,
                                                    "provider_run_id": provider_run_id}),
                                                Some(&claim.execution_id),
                                                Some(&claim.task_id)).await;
                                            handle.notify("session/cancel",
                                                json!({"sessionId": acp_session_id})).await;
                                        }
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                } else if method == "session/request_permission" {
                    let request_key = msg["id"].to_string();
                    if responded.contains(&request_key) {
                        continue 'prompt;
                    }
                    let params = msg["params"].clone();
                    let capability = crate::bridge::capability_for_tool(&params);
                    let target_path =
                        crate::bridge::extract_target_path(&params["toolCall"]);
                    let command =
                        crate::bridge::extract_command(&params["toolCall"]);
                    let external_tool =
                        params["toolCall"]["toolCallId"].as_str().unwrap_or("").to_string();
                    let tool_row_id = format!(
                        "wftool-{}",
                        &sha256_hex(format!("{}:{external_tool}", claim.task_id)
                            .as_bytes())[..32]);
                    let approval_id = new_id();
                    approval_ids.push(approval_id.clone());
                    // R2 policy denial (read-only mutation / not
                    // allowlisted / unknown on read-only): denied
                    // by policy before any grant or user gate —
                    // approval cannot override it. Approval-
                    // required mutation falls through to the gate.
                    if let Some((profile, allowed)) = &tool_policy {
                        let tool_name = raxor_agent::tool_name_for_acp(
                            params["toolCall"]["kind"].as_str().unwrap_or(""),
                            params["toolCall"]["title"].as_str().unwrap_or(""),
                        );
                        if let Err(message) = raxor_agent::authorize_tool(
                            profile,
                            allowed,
                            &tool_name,
                            &raxor_agent::ToolPolicy::default(),
                            None,
                        ) {
                            if !message.starts_with("approval required") {
                                gate_denied = true;
                                let _ = crate::db::execute(&st.pool,
                                    "INSERT INTO approvals (id, conversation_id, session_id, \
                                     run_id, workflow_run_id, task_id, \
                                     transition_execution_id, tool_call_id, capability, \
                                     target_json, workspace_id, worktree_id, status, scope, \
                                     policy_revision, created_at, decided_at, decided_by) \
                                     VALUES (?,?,?,?,?,?,?,?,?,?,?,?,'denied','policy',1,?,?, 'policy')",
                                    &[json!(approval_id), json!(conversation_id),
                                      json!(session_record_id), json!(provider_run_id),
                                      json!(run_id), json!(claim.task_id),
                                      json!(claim.execution_id), json!(external_tool),
                                      json!(capability),
                                      json!(json!({"toolCall": params["toolCall"],
                                          "tool_name": tool_name,
                                          "profile": profile.name,
                                          "message": message}).to_string()),
                                      workspace_id.clone().map(|w| json!(w)).unwrap_or(Value::Null),
                                      worktree_id.clone().map(|w| json!(w)).unwrap_or(Value::Null),
                                      json!(now_rfc3339()), json!(now_rfc3339())]).await;
                                let _ = crate::db::execute(&st.pool,
                                    "UPDATE tool_calls SET approval_id = ? WHERE id = ?",
                                    &[json!(approval_id), json!(tool_row_id)]).await;
                                responded.insert(request_key);
                                let option = crate::bridge::choose_permission_option(
                                    &params["options"], "deny");
                                match option {
                                    Some(option) => handle.respond(&msg["id"],
                                        json!({"outcome": {"outcome": "selected",
                                            "optionId": option}})).await,
                                    None => handle.respond(&msg["id"],
                                        json!({"outcome": {"outcome": "cancelled"}})).await,
                                }
                                let _ = append_event_standalone(st, run_id,
                                    "GateDeniedByPolicy",
                                    json!({"kind": "approval", "gate_id": approval_id,
                                        "tool_name": tool_name,
                                        "profile": profile.name,
                                        "read_only": profile.read_only,
                                        "message": message,
                                        "provider_run_id": provider_run_id}),
                                    Some(&claim.execution_id), Some(&claim.task_id)).await;
                                continue 'prompt;
                            }
                        }
                    }
                    // Scoped grant auto-approves with a durable row so
                    // the anchor exists either way (§15.9).
                    let grant = crate::bridge::find_grant(
                        st, &session_record_id, Some(conversation_id.as_str()),
                        workspace_id.as_deref(),
                        &capability, target_path.as_deref(),
                        command.as_deref()).await;
                    if grant.is_some() {
                        if let Some(option) = crate::bridge::choose_permission_option(
                            &params["options"], "allow_once")
                        {
                            let _ = crate::db::execute(&st.pool,
                                "INSERT INTO approvals (id, conversation_id, session_id, \
                                 run_id, workflow_run_id, task_id, \
                                 transition_execution_id, tool_call_id, capability, \
                                 target_json, workspace_id, worktree_id, status, scope, \
                                 policy_revision, created_at, decided_at, decided_by) \
                                 VALUES (?,?,?,?,?,?,?,?,?,?,?,?,'approved','auto_grant',1,?,?, 'grant')",
                                &[json!(approval_id), json!(conversation_id),
                                  json!(session_record_id), json!(provider_run_id),
                                  json!(run_id), json!(claim.task_id),
                                  json!(claim.execution_id), json!(external_tool),
                                  json!(capability),
                                  json!(json!({"toolCall": params["toolCall"],
                                      "options": params["options"],
                                      "path": target_path}).to_string()),
                                  workspace_id.clone().map(|w| json!(w)).unwrap_or(Value::Null),
                                  worktree_id.clone().map(|w| json!(w)).unwrap_or(Value::Null),
                                  json!(now_rfc3339()), json!(now_rfc3339())]).await;
                            let _ = crate::db::execute(&st.pool,
                                "UPDATE tool_calls SET approval_id = ? WHERE id = ?",
                                &[json!(approval_id), json!(tool_row_id)]).await;
                            responded.insert(request_key);
                            handle.respond(&msg["id"], json!({"outcome":
                                {"outcome": "selected", "optionId": option}})).await;
                            let _ = append_event_standalone(st, run_id, "GateAutoGranted",
                                json!({"kind": "approval", "gate_id": approval_id,
                                    "capability": capability,
                                    "provider_run_id": provider_run_id}),
                                Some(&claim.execution_id), Some(&claim.task_id)).await;
                            continue 'prompt;
                        }
                    }
                    set_agent_statuses(
                        st,
                        run_id,
                        claim,
                        &provider_run_id,
                        "waiting_gate",
                        "waiting_gate",
                        Some("waiting_gate"),
                    )
                    .await;
                    let grant_root = crate::llm_tools::bound_root(
                        st,
                        workspace_id.as_deref(),
                        worktree_id.as_deref(),
                    )
                    .await
                    .map(|r| r.to_string_lossy().to_string());
                    let _ = crate::db::execute(&st.pool,
                        "INSERT INTO approvals (id, conversation_id, session_id, \
                         run_id, workflow_run_id, task_id, transition_execution_id, \
                         tool_call_id, capability, target_json, workspace_id, \
                         worktree_id, status, policy_revision, created_at) \
                         VALUES (?,?,?,?,?,?,?,?,?,?,?,?,'pending',1,?)",
                        &[json!(approval_id), json!(conversation_id),
                          json!(session_record_id), json!(provider_run_id),
                          json!(run_id), json!(claim.task_id),
                          json!(claim.execution_id), json!(external_tool),
                          json!(capability),
                          json!(json!({"toolCall": params["toolCall"],
                              "options": params["options"],
                              "path": target_path,
                              "command": command,
                              "grantScope": crate::bridge::grant_scope_label(&capability),
                              "grantRoot": grant_root,
                              "defaultGrantScope": crate::bridge::default_grant_scope(
                                  &capability, target_path.as_deref(),
                                  command.as_deref(), grant_root.as_deref()),
                              "scopeOptions": crate::bridge::grant_scope_options(
                                  &capability, target_path.as_deref(),
                                  grant_root.as_deref(), command.as_deref())}).to_string()),
                          workspace_id.clone().map(|w| json!(w)).unwrap_or(Value::Null),
                          worktree_id.clone().map(|w| json!(w)).unwrap_or(Value::Null),
                          json!(now_rfc3339())]).await;
                    let _ = crate::db::execute(&st.pool,
                        "UPDATE tool_calls SET approval_id = ? WHERE id = ?",
                        &[json!(approval_id), json!(tool_row_id)]).await;
                    let outcome = wait_for_gate(
                        st, run_id, claim, &provider_run_id,
                        "approval", &approval_id, deadline, driver).await;
                    responded.insert(request_key);
                    match outcome {
                        GateWait::Approved => {
                            let decision = fetch_one(&st.pool,
                                "SELECT scope FROM approvals WHERE id = ?",
                                &[json!(approval_id)]).await.ok().flatten()
                                .and_then(|r| r["scope"].as_str().map(|s| s.to_string()))
                                .unwrap_or_else(|| "allow_once".into());
                            let option = crate::bridge::choose_permission_option(
                                &params["options"], &decision);
                            match option {
                                Some(option) => handle.respond(&msg["id"],
                                    json!({"outcome": {"outcome": "selected",
                                        "optionId": option}})).await,
                                None => handle.respond(&msg["id"],
                                    json!({"outcome": {"outcome": "cancelled"}})).await,
                            }
                        }
                        GateWait::Denied => {
                            gate_denied = true;
                            let option = crate::bridge::choose_permission_option(
                                &params["options"], "deny");
                            match option {
                                Some(option) => handle.respond(&msg["id"],
                                    json!({"outcome": {"outcome": "selected",
                                        "optionId": option}})).await,
                                None => handle.respond(&msg["id"],
                                    json!({"outcome": {"outcome": "cancelled"}})).await,
                            }
                        }
                        GateWait::Cancelled => {
                            handle.respond(&msg["id"],
                                json!({"outcome": {"outcome": "cancelled"}})).await;
                            cancel_sent = true;
                            cancel_deadline =
                                Some(Instant::now() + Duration::from_secs(5));
                        }
                        GateWait::TimedOut => {
                            handle.respond(&msg["id"],
                                json!({"outcome": {"outcome": "cancelled"}})).await;
                            timed_out = true;
                            timeout_deadline =
                                Some(Instant::now() + Duration::from_secs(2));
                        }
                    }
                } else if method == "elicitation/create" {
                    let request_key = msg["id"].to_string();
                    if responded.contains(&request_key) {
                        continue 'prompt;
                    }
                    let params = msg["params"].clone();
                    let elicitation_id = new_id();
                    elicitation_ids.push(elicitation_id.clone());
                    set_agent_statuses(
                        st,
                        run_id,
                        claim,
                        &provider_run_id,
                        "waiting_gate",
                        "waiting_gate",
                        Some("waiting_gate"),
                    )
                    .await;
                    let _ = crate::db::execute(&st.pool,
                        "INSERT INTO elicitations (id, conversation_id, session_id, \
                         run_id, workflow_run_id, task_id, \
                         transition_execution_id, message, mode, schema_json, \
                         status, created_at) \
                         VALUES (?,?,?,?,?,?,?,?,?,?,'pending',?)",
                        &[json!(elicitation_id), json!(conversation_id),
                          json!(session_record_id), json!(provider_run_id),
                          json!(run_id), json!(claim.task_id),
                          json!(claim.execution_id),
                          json!(params["message"].as_str().unwrap_or("")),
                          json!(params["mode"].as_str().unwrap_or("form")),
                          json!(params["requestedSchema"].to_string()),
                          json!(now_rfc3339())]).await;
                    let outcome = wait_for_gate(
                        st, run_id, claim, &provider_run_id,
                        "elicitation", &elicitation_id, deadline, driver).await;
                    responded.insert(request_key);
                    match outcome {
                        GateWait::Approved => {
                            let answer = fetch_one(&st.pool,
                                "SELECT answer_json FROM elicitations WHERE id = ?",
                                &[json!(elicitation_id)]).await.ok().flatten()
                                .map(|r| r["answer_json"].clone())
                                .unwrap_or_else(|| json!({}));
                            handle.respond(&msg["id"], json!({
                                "action": "accept", "content": answer})).await;
                        }
                        GateWait::Denied => {
                            gate_denied = true;
                            let action = fetch_one(&st.pool,
                                "SELECT action FROM elicitations WHERE id = ?",
                                &[json!(elicitation_id)]).await.ok().flatten()
                                .and_then(|r| r["action"].as_str().map(|s| s.to_string()))
                                .unwrap_or_else(|| "decline".into());
                            handle.respond(&msg["id"],
                                json!({"action": action})).await;
                        }
                        GateWait::Cancelled => {
                            handle.respond(&msg["id"],
                                json!({"action": "cancel"})).await;
                            cancel_sent = true;
                            cancel_deadline =
                                Some(Instant::now() + Duration::from_secs(5));
                        }
                        GateWait::TimedOut => {
                            handle.respond(&msg["id"],
                                json!({"action": "cancel"})).await;
                            timed_out = true;
                            timeout_deadline =
                                Some(Instant::now() + Duration::from_secs(2));
                        }
                    }
                }
            }
            done = &mut done_rx => {
                prompt_result = Some(done.unwrap_or_else(|_|
                    Err(anyhow::anyhow!("prompt task lost"))));
                break 'prompt;
            }
            _ = tokio::time::sleep(Duration::from_millis(50)) => {
                if !cancel_sent
                    && (is_cancel_requested(st, run_id).await
                        || driver.map(|d| d.is_cancelled()).unwrap_or(false))
                {
                    // Durable cancellation propagates to the agent;
                    // confirmation waits for prompt termination.
                    handle.notify("session/cancel",
                        json!({"sessionId": acp_session_id})).await;
                    cancel_sent = true;
                    cancel_deadline =
                        Some(Instant::now() + Duration::from_secs(5));
                    let _ = append_event_standalone(st, run_id,
                        "CancellationPropagated",
                        json!({"transition_key": transition.key,
                            "provider_run_id": provider_run_id,
                            "session_record_id": session_record_id}),
                        Some(&claim.execution_id), Some(&claim.task_id)).await;
                }
                if let Some(limit) = cancel_deadline {
                    if Instant::now() >= limit {
                        break 'prompt;
                    }
                }
                if !timed_out && Instant::now() >= deadline {
                    timed_out = true;
                    handle.notify("session/cancel",
                        json!({"sessionId": acp_session_id})).await;
                    timeout_deadline =
                        Some(Instant::now() + Duration::from_secs(2));
                    let _ = append_event_standalone(st, run_id, "TaskTimedOut",
                        json!({"transition_key": transition.key,
                            "timeout_ms": timeout_ms,
                            "provider_run_id": provider_run_id}),
                        Some(&claim.execution_id), Some(&claim.task_id)).await;
                }
                if let Some(limit) = timeout_deadline {
                    if Instant::now() >= limit {
                        break 'prompt;
                    }
                }
            }
        }
    }
    // Drain trailing updates already broadcast.
    while let Ok(msg) = events_rx.try_recv() {
        if msg["method"] == "session/update" {
            let upd = &msg["params"]["update"];
            if upd["sessionUpdate"] == "agent_message_chunk" {
                if let Some(chunk) = upd["content"]["text"].as_str() {
                    text.push_str(chunk);
                }
            } else if matches!(
                upd["sessionUpdate"].as_str(),
                Some("tool_call") | Some("tool_call_update")
            ) {
                tool_started = true;
                let (tool_id, _) = record_tool_call(st, run_id, claim, &provider_run_id, upd).await;
                if !tool_call_ids.contains(&tool_id) {
                    tool_call_ids.push(tool_id);
                }
                capture_agent_artifacts(
                    st,
                    run_id,
                    &conversation_id,
                    claim,
                    &provider_run_id,
                    &session_record_id,
                    upd,
                    &mut artifact_ids,
                )
                .await;
            }
        }
    }

    let finish_provider = |status: &'static str| {
        let pool = st.pool.clone();
        let id = provider_run_id.clone();
        async move {
            let _ = crate::db::execute(
                &pool,
                "UPDATE runs SET status = ?, completed_at = ? WHERE id = ?",
                &[json!(status), json!(now_rfc3339()), json!(id)],
            )
            .await;
        }
    };

    // Cancellation confirmed by prompt termination, or unconfirmed
    // after the grace window (unknown, never assumed stopped).
    if cancel_sent || is_cancel_requested(st, run_id).await {
        match &prompt_result {
            Some(_) => {
                finish_provider("cancelled").await;
                return Err(agent_failure(
                    "cancelled",
                    "workflow cancellation confirmed by agent prompt termination",
                    false,
                ));
            }
            None => {
                return Err(agent_failure(
                    "unknown_external_effect",
                    "cancellation requested but agent did not confirm termination",
                    false,
                ));
            }
        }
    }
    if timed_out {
        return match &prompt_result {
            Some(Ok(result)) if result["stopReason"] == "cancelled" => {
                finish_provider("failed").await;
                Err(agent_failure(
                    "timeout",
                    format!("agent task timed out after {timeout_ms}ms (agent confirmed cancel)"),
                    false,
                ))
            }
            _ => Err(agent_failure(
                "unknown_external_effect",
                format!(
                    "agent task timed out after {timeout_ms}ms without confirmed \
                     termination; external effect is unknown"
                ),
                false,
            )),
        };
    }
    let result = match prompt_result {
        Some(Ok(result)) => result,
        Some(Err(e)) => {
            if tool_started {
                return Err(agent_failure(
                    "unknown_external_effect",
                    format!(
                        "agent prompt failed after tool calls started; \
                         external effect is unknown: {e}"
                    ),
                    false,
                ));
            }
            finish_provider("failed").await;
            return Err(agent_failure(
                "agent_error",
                format!("agent prompt failed before any tool effect: {e}"),
                true,
            ));
        }
        None => {
            return Err(agent_failure(
                "unknown_external_effect",
                "agent prompt ended without a result; external effect is unknown",
                false,
            ));
        }
    };
    let stop_reason = result["stopReason"].as_str().unwrap_or("end_turn");
    if stop_reason == "cancelled" {
        finish_provider("cancelled").await;
        return Err(agent_failure(
            "cancelled",
            "agent reported stopReason=cancelled",
            false,
        ));
    }
    if gate_denied && args.on_denial == "branch" {
        finish_provider("completed").await;
        return Err(agent_failure(
            "gate_denied",
            "approval/elicitation denied; following declared denial branch",
            false,
        ));
    }

    let mut output = json!({
        "text": text,
        "stop_reason": stop_reason,
        "provider_run_id": provider_run_id,
        "session_record_id": session_record_id,
        "acp_session_id": acp_session_id,
        "profile_id": args.profile_id,
        "profile_revision": profile_revision,
        "agent_id": agent_id,
        "tool_call_ids": tool_call_ids,
        "artifact_ids": artifact_ids,
        "approval_ids": approval_ids,
        "elicitation_ids": elicitation_ids,
        "context_package_hash": package_hash,
        "executor_key": crate::acp_executor::ACP_EXECUTOR_KEY,
        "session_setup": session_label.as_str(),
        "session_resumed": session_label.is_resume(),
        "gate_denied": gate_denied,
        "subagent_profile": tool_policy.as_ref().map(|(p, _)| p.name.clone()),
        "read_only": tool_policy.as_ref().map(|(p, _)| p.read_only),
        "tool_allowlist": tool_policy.as_ref().map(|(_, a)| a.clone()),
    });
    if let Some(first) = artifact_ids.first() {
        output["artifact_id"] = json!(first);
    }

    // Dynamic expansion (§7.4): child work is data, validated
    // against bounds before any overlay exists.
    if args.expand {
        expand_agent_output(st, run_id, claim, &run, &args, &text, &mut output).await?;
    }

    // Persist the provider result before transition completion so a
    // crash in between is queryable on restart (§12), and anchor the
    // assistant message to the provider run without moving the
    // conversation head.
    let _ = crate::db::execute(
        &st.pool,
        "UPDATE tasks SET output_json = ? WHERE id = ?",
        &[json!(output.to_string()), json!(claim.task_id)],
    )
    .await;
    finish_provider("completed").await;
    let message_id = format!("wfmsg-{}", &sha256_hex(claim.task_id.as_bytes())[..32]);
    let _ = crate::db::execute(
        &st.pool,
        "INSERT INTO messages (id, conversation_id, run_id, role, \
         content_json, parts_json, sequence, branch_id, created_at) \
         VALUES (?,?,?,'assistant',?,?,
           (SELECT COALESCE(MAX(sequence),0)+1 FROM messages WHERE conversation_id = ?),
           ?,?) ON CONFLICT(id) DO NOTHING",
        &[
            json!(message_id),
            json!(conversation_id),
            json!(provider_run_id),
            json!(json!({
                "text": text,
                "workflow_run_id": run_id,
                "task_id": claim.task_id,
                "transition_execution_id": claim.execution_id,
                "transition_key": transition.key,
            })
            .to_string()),
            json!(json!([{"type": "text", "text": text}]).to_string()),
            json!(conversation_id),
            json!(format!("workflow:{run_id}")),
            json!(now_rfc3339()),
        ],
    )
    .await;
    Ok(output)
}

/// Park a claim whose external effect is unknown (§12/§15.11): no
/// blind replay, explicit resolve command required.
async fn mark_unknown_claim(
    st: &AppState,
    run_id: &str,
    claim: &Claim,
    failure: &HandlerFailure,
) -> anyhow::Result<()> {
    let mut conn = begin_run_txn(st, run_id).await?;
    let result = async {
        let run = fetch_one_conn(
            st,
            &mut conn,
            "SELECT * FROM workflow_runs WHERE id = ?",
            &[json!(run_id)],
        )
        .await?
        .ok_or_else(|| anyhow::anyhow!("run vanished"))?;
        let now = now_rfc3339();
        exec_conn(
            st,
            &mut conn,
            "UPDATE transition_executions SET status = 'unknown', \
             effect_status = 'unknown', error_class = ?, error_json = ?, \
             reconciliation_json = ? WHERE id = ?",
            &[
                json!(failure.error_class),
                json!(json!({"error_class": failure.error_class,
                    "message": failure.message})
                .to_string()),
                json!(json!({"classification": "unknown",
                    "reason": failure.message,
                    "classified_at": now})
                .to_string()),
                json!(claim.execution_id),
            ],
        )
        .await?;
        exec_conn(
            st,
            &mut conn,
            "UPDATE tasks SET status = 'unknown' WHERE id = ?",
            &[json!(claim.task_id)],
        )
        .await?;
        exec_conn(
            st,
            &mut conn,
            "UPDATE runs SET status = 'unknown' WHERE task_id = ? \
             AND status IN ('running', 'waiting_gate', 'cancel_requested')",
            &[json!(claim.task_id)],
        )
        .await?;
        // Ledger: effect stays unknown (operator resolution
        // required); the worker lease is released.
        settle_claim_conn(
            st,
            &mut conn,
            run_id,
            claim,
            "unknown",
            Some(json!({
                "error_class": failure.error_class,
                "message": failure.message,
            })),
        )
        .await?;
        if run["status"] != "cancel_requested" {
            exec_conn(
                st,
                &mut conn,
                "UPDATE workflow_runs SET status = 'needs_reconciliation' \
                 WHERE id = ?",
                &[json!(run_id)],
            )
            .await?;
        }
        append_event(
            st,
            &mut conn,
            &run,
            "UnknownExternalEffect",
            json!({
                "transition_key": claim.transition.key,
                "attempt": claim.attempt,
                "classification": "unknown",
                "message": failure.message,
                "resolution_required": true,
            }),
            None,
            Some(&claim.execution_id),
            Some(&claim.task_id),
        )
        .await?;
        Ok::<(), anyhow::Error>(())
    }
    .await;
    match result {
        Ok(()) => commit(&mut conn).await,
        Err(e) => {
            rollback(&mut conn).await;
            Err(e)
        }
    }
}

/// Reconstruct a Claim from durable rows (queryable harvest /
/// explicit resolve), without re-invoking the agent.
async fn build_claim_from_db(
    st: &AppState,
    run: &Value,
    execution: &Value,
) -> anyhow::Result<Option<Claim>> {
    let mut conn = begin_run_txn(st, run["id"].as_str().unwrap_or_default()).await?;
    let def = load_union_def_conn(st, &mut conn, run).await;
    rollback(&mut conn).await;
    let def = def?;
    let transition_key = execution["transition_key"].as_str().unwrap_or_default();
    let Some(transition) = def.transition(transition_key).cloned() else {
        return Ok(None);
    };
    let binding = execution["token_binding_key"].as_str().unwrap_or_default();
    let mut consumed = Vec::new();
    for key in binding
        .split('+')
        .filter(|k| !k.is_empty() && *k != "empty")
    {
        if let Ok(Some(token)) = fetch_one(
            &st.pool,
            "SELECT * FROM workflow_tokens WHERE workflow_run_id = ? \
             AND token_key = ?",
            &[run["id"].clone(), json!(key)],
        )
        .await
        {
            consumed.push(token);
        }
    }
    let task = fetch_one(
        &st.pool,
        "SELECT * FROM tasks WHERE transition_execution_id = ? \
         ORDER BY created_at DESC LIMIT 1",
        &[execution["id"].clone()],
    )
    .await?;
    let inputs: Vec<(String, Value)> = task
        .as_ref()
        .and_then(|t| t["input_json"]["inputs"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|i| Some((i["place"].as_str()?.to_string(), i["payload"].clone())))
        .collect();
    Ok(Some(Claim {
        execution_id: execution["id"].as_str().unwrap_or_default().to_string(),
        task_id: task
            .as_ref()
            .and_then(|t| t["id"].as_str().map(|s| s.to_string()))
            .unwrap_or_default(),
        transition,
        consumed,
        failed_inputs: vec![],
        inputs,
        read_inputs: vec![],
        attempt: execution["attempt"].as_i64().unwrap_or(1),
    }))
}

/// Restart reconciliation (§12): classify every claim not owned by a
/// live driver in this process. Safely-retryable claims release
/// their tokens for a new attempt (prior attempt preserved);
/// queryable results are harvested; pending gates wait; dispatched
/// agent effects with no persisted result become unknown and park
/// the run for explicit resolution. A gate decided while no driver
/// was live follows the denial branch, or becomes unknown when
/// approved (the same prompt cannot resume after restart).
pub async fn reconcile_stale_run(st: &AppState, run_id: &str) -> anyhow::Result<()> {
    if !st.cfg.workflows_enabled {
        return Ok(());
    }
    let Some(run) = fetch_one(
        &st.pool,
        "SELECT * FROM workflow_runs WHERE id = ?",
        &[json!(run_id)],
    )
    .await?
    else {
        return Ok(());
    };
    if matches!(
        run["status"].as_str(),
        Some("completed") | Some("failed") | Some("cancelled")
    ) {
        return Ok(());
    }
    let executions = fetch_all(
        &st.pool,
        "SELECT * FROM transition_executions WHERE workflow_run_id = ? \
         AND status IN ('claimed', 'waiting_gate') ORDER BY created_at",
        &[json!(run_id)],
    )
    .await?;
    for execution in executions {
        let execution_id = execution["id"].as_str().unwrap_or_default().to_string();
        if st
            .workflow_live_claims
            .lock()
            .unwrap()
            .contains(&execution_id)
        {
            continue;
        }
        let epoch_current = execution["claim_epoch"].as_str() == Some(process_epoch());
        if epoch_current && execution["status"] == "claimed" {
            // Grace for the claim->execute window in this process.
            let age_ms = execution["created_at"]
                .as_str()
                .and_then(parse_rfc3339_ms)
                .map(|t| now_ms() - t)
                .unwrap_or(i64::MAX);
            if age_ms < 2000 {
                continue;
            }
        }
        let task = fetch_one(
            &st.pool,
            "SELECT * FROM tasks WHERE transition_execution_id = ? \
             ORDER BY created_at DESC LIMIT 1",
            &[json!(execution_id)],
        )
        .await?;
        let task_id = task
            .as_ref()
            .and_then(|t| t["id"].as_str().map(|s| s.to_string()))
            .unwrap_or_default();
        let pending_approval = fetch_one(
            &st.pool,
            "SELECT * FROM approvals WHERE transition_execution_id = ? \
             AND status = 'pending' ORDER BY created_at DESC LIMIT 1",
            &[json!(execution_id)],
        )
        .await?;
        let pending_elicitation = fetch_one(
            &st.pool,
            "SELECT * FROM elicitations WHERE transition_execution_id = ? \
             AND status = 'pending' ORDER BY created_at DESC LIMIT 1",
            &[json!(execution_id)],
        )
        .await?;
        let gate_pending = pending_approval.is_some() || pending_elicitation.is_some();
        // Gate decided with no live driver (restart): denial can
        // branch safely; approval cannot resume the dead prompt.
        // HITL handoff parks in waiting_gate without an
        // approval/elicitation gate row: its durable state is
        // lake_dir/handoffs.json and the idempotency key
        // workflow:{run}:{transition} re-finds it, so a stale
        // claim is safely retryable (classify below), never
        // unknown_external_effect.
        if execution["status"] == "waiting_gate"
            && !gate_pending
            && execution["handler_key"] != "raxor.hitl_handoff"
        {
            let denied_approval = fetch_one(
                &st.pool,
                "SELECT id FROM approvals WHERE transition_execution_id = ? \
                 AND status = 'denied' LIMIT 1",
                &[json!(execution_id)],
            )
            .await?;
            let declined_elicitation = fetch_one(
                &st.pool,
                "SELECT id FROM elicitations WHERE transition_execution_id = ? \
                 AND status = 'answered' AND action != 'accept' LIMIT 1",
                &[json!(execution_id)],
            )
            .await?;
            if denied_approval.is_some() || declined_elicitation.is_some() {
                if let Some(claim) = build_claim_from_db(st, &run, &execution).await? {
                    let _ = append_event_standalone(
                        st,
                        run_id,
                        "ReconciliationClassified",
                        json!({"classification": "waiting_for_user",
                            "resolution": "gate_denied_branch",
                            "transition_key": execution["transition_key"]}),
                        Some(&execution_id),
                        Some(&task_id),
                    )
                    .await;
                    // Run must leave waiting_gate for fail_claim.
                    let _ = crate::db::execute(
                        &st.pool,
                        "UPDATE workflow_runs SET status = 'running' \
                         WHERE id = ? AND status = 'waiting_gate'",
                        &[json!(run_id)],
                    )
                    .await;
                    fail_claim(
                        st,
                        run_id,
                        &claim,
                        &agent_failure(
                            "gate_denied",
                            "gate denied while no driver was live; \
                             following declared denial branch",
                            false,
                        ),
                    )
                    .await?;
                }
                continue;
            }
            // Approved/accepted (or gate vanished): unknown.
            if let Some(claim) = build_claim_from_db(st, &run, &execution).await? {
                mark_unknown_claim(
                    st,
                    run_id,
                    &claim,
                    &agent_failure(
                        "unknown_external_effect",
                        "gate was approved while no driver was live; the \
                         original prompt cannot resume after restart",
                        false,
                    ),
                )
                .await?;
            }
            continue;
        }
        let provider = if task_id.is_empty() {
            None
        } else {
            fetch_one(
                &st.pool,
                "SELECT * FROM runs WHERE task_id = ? ORDER BY created_at DESC LIMIT 1",
                &[json!(task_id)],
            )
            .await?
        };
        let provider_completed_with_output = provider
            .as_ref()
            .map(|p| p["status"] == "completed")
            .unwrap_or(false)
            && task
                .as_ref()
                .map(|t| !t["output_json"].is_null())
                .unwrap_or(false);
        let class = classify_reconciliation(
            execution["handler_key"].as_str().unwrap_or_default(),
            !execution["prompt_dispatched_at"].is_null(),
            provider_completed_with_output,
            gate_pending,
        );
        match class {
            ReconciliationClass::WaitingForUser => {
                if execution["status"] != "waiting_gate" || run["status"] != "waiting_gate" {
                    let _ = crate::db::execute(
                        &st.pool,
                        "UPDATE transition_executions SET status = 'waiting_gate', \
                         reconciliation_json = ? WHERE id = ?",
                        &[
                            json!(json!({"classification": "waiting_for_user",
                                "classified_at": now_rfc3339()})
                            .to_string()),
                            json!(execution_id),
                        ],
                    )
                    .await;
                    if run["status"] != "cancel_requested" {
                        let _ = crate::db::execute(
                            &st.pool,
                            "UPDATE workflow_runs SET status = 'waiting_gate' \
                             WHERE id = ?",
                            &[json!(run_id)],
                        )
                        .await;
                    }
                    let _ = append_event_standalone(
                        st,
                        run_id,
                        "ReconciliationClassified",
                        json!({"classification": "waiting_for_user",
                            "transition_key": execution["transition_key"]}),
                        Some(&execution_id),
                        Some(&task_id),
                    )
                    .await;
                }
            }
            ReconciliationClass::Queryable => {
                let _ = append_event_standalone(
                    st,
                    run_id,
                    "ReconciliationClassified",
                    json!({"classification": "queryable",
                        "transition_key": execution["transition_key"],
                        "provider_run_id": provider.as_ref().map(|p| p["id"].clone())}),
                    Some(&execution_id),
                    Some(&task_id),
                )
                .await;
                if let Some(claim) = build_claim_from_db(st, &run, &execution).await? {
                    let output = task
                        .as_ref()
                        .map(|t| t["output_json"].clone())
                        .unwrap_or_else(|| json!({}));
                    let _ = crate::db::execute(
                        &st.pool,
                        "UPDATE workflow_runs SET status = 'running' \
                         WHERE id = ? AND status IN ('waiting_gate', 'needs_reconciliation')",
                        &[json!(run_id)],
                    )
                    .await;
                    complete_claim(st, run_id, &claim, output).await?;
                }
            }
            ReconciliationClass::SafelyRetryable => {
                let mut conn = begin_run_txn(st, run_id).await?;
                let result = async {
                    let fresh = fetch_one_conn(
                        st,
                        &mut conn,
                        "SELECT * FROM workflow_runs WHERE id = ?",
                        &[json!(run_id)],
                    )
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("run vanished"))?;
                    exec_conn(
                        st,
                        &mut conn,
                        "UPDATE transition_executions SET status = 'failed', \
                         effect_status = 'reconciled_safely_retryable', \
                         error_class = 'reconciled_safely_retryable', \
                         error_json = ?, reconciliation_json = ?, \
                         completed_at = ? WHERE id = ?",
                        &[
                            json!(json!({"error_class": "reconciled_safely_retryable",
                                "message": "stale claim released; no external \
                                            effect was dispatched"})
                            .to_string()),
                            json!(json!({"classification": "safely_retryable",
                                "classified_at": now_rfc3339()})
                            .to_string()),
                            json!(now_rfc3339()),
                            json!(execution_id),
                        ],
                    )
                    .await?;
                    exec_conn(
                        st,
                        &mut conn,
                        "UPDATE tasks SET status = 'reconciled', \
                         completed_at = ? WHERE id = ?",
                        &[json!(now_rfc3339()), json!(task_id)],
                    )
                    .await?;
                    settle_effect_lease_conn(
                        st,
                        &mut conn,
                        run_id,
                        execution["transition_key"].as_str().unwrap_or_default(),
                        execution["token_binding_key"].as_str().unwrap_or_default(),
                        execution["attempt"].as_i64().unwrap_or(1),
                        "failed",
                        Some(json!({
                            "error_class": "reconciled_safely_retryable",
                            "message": "stale claim released; no external effect was dispatched",
                        })),
                    )
                    .await?;
                    // Release claimed tokens for the next attempt;
                    // the prior attempt row is preserved.
                    let binding = execution["token_binding_key"].as_str().unwrap_or_default();
                    for key in binding.split('+').filter(|k| !k.is_empty()) {
                        exec_conn(
                            st,
                            &mut conn,
                            "UPDATE workflow_tokens SET state = 'active', \
                             updated_at = ? WHERE workflow_run_id = ? \
                             AND token_key = ? AND state = 'claimed'",
                            &[json!(now_rfc3339()), json!(run_id), json!(key)],
                        )
                        .await?;
                    }
                    if fresh["status"] == "waiting_gate"
                        || fresh["status"] == "needs_reconciliation"
                    {
                        exec_conn(
                            st,
                            &mut conn,
                            "UPDATE workflow_runs SET status = 'running' \
                             WHERE id = ?",
                            &[json!(run_id)],
                        )
                        .await?;
                    }
                    append_event(
                        st,
                        &mut conn,
                        &fresh,
                        "ReconciliationClassified",
                        json!({"classification": "safely_retryable",
                            "transition_key": execution["transition_key"],
                            "attempt": execution["attempt"]}),
                        None,
                        Some(&execution_id),
                        Some(&task_id),
                    )
                    .await?;
                    Ok::<(), anyhow::Error>(())
                }
                .await;
                match result {
                    Ok(()) => commit(&mut conn).await?,
                    Err(e) => {
                        rollback(&mut conn).await;
                        return Err(e);
                    }
                }
            }
            ReconciliationClass::Unknown => {
                if let Some(claim) = build_claim_from_db(st, &run, &execution).await? {
                    mark_unknown_claim(
                        st,
                        run_id,
                        &claim,
                        &agent_failure(
                            "unknown_external_effect",
                            "stale claim after restart: prompt was dispatched \
                             and no provider result is persisted",
                            false,
                        ),
                    )
                    .await?;
                }
            }
        }
    }
    Ok(())
}

/// POST /api/v1/workflow-runs/{id}/executions/{execution_id}/resolve
/// Explicit human reconciliation of an unknown external effect
/// (§12): mark_failed (denial/failure branch), mark_completed with
/// a supplied output, or retry as a new attempt. Never automatic.
pub async fn resolve_execution(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path((id, execution_id)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let run = owned_run(&st, &owner_id, &id).await?;
    let resolution = body["resolution"].as_str().unwrap_or_default().to_string();
    if !matches!(
        resolution.as_str(),
        "mark_failed" | "mark_completed" | "retry"
    ) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "resolution must be mark_failed|mark_completed|retry",
        ));
    }
    let execution = fetch_one(
        &st.pool,
        "SELECT * FROM transition_executions WHERE id = ? AND workflow_run_id = ?",
        &[json!(execution_id), json!(id)],
    )
    .await?
    .ok_or_else(|| not_found("transition execution"))?;
    if execution["status"] != "unknown" {
        // Idempotent replay of the same resolution.
        if execution["reconciliation_json"]["resolution"].as_str() == Some(resolution.as_str()) {
            let fresh = owned_run(&st, &owner_id, &id).await?;
            return Ok(Json(run_snapshot(&st, &fresh).await?).into_response());
        }
        return Err(err(
            StatusCode::CONFLICT,
            "only an unknown execution can be resolved",
        ));
    }
    let claim = build_claim_from_db(&st, &run, &execution)
        .await?
        .ok_or_else(|| not_found("transition"))?;
    let note = body["note"].as_str().unwrap_or_default().to_string();
    // Record the resolution on the preserved attempt first.
    let mut reconciliation = execution["reconciliation_json"].clone();
    if !reconciliation.is_object() {
        reconciliation = json!({"classification": "unknown"});
    }
    reconciliation["resolution"] = json!(resolution);
    reconciliation["resolved_by"] = json!(owner_id);
    reconciliation["resolved_at"] = json!(now_rfc3339());
    reconciliation["note"] = json!(note);
    crate::db::execute(
        &st.pool,
        "UPDATE transition_executions SET reconciliation_json = ? WHERE id = ?",
        &[json!(reconciliation.to_string()), json!(execution_id)],
    )
    .await?;
    let _ = append_event_standalone(
        &st,
        &id,
        "EffectResolved",
        json!({
            "resolution": resolution,
            "transition_key": execution["transition_key"],
            "attempt": execution["attempt"],
            "note": note,
        }),
        Some(&execution_id),
        Some(&claim.task_id),
    )
    .await;
    match resolution.as_str() {
        "mark_completed" => {
            let output = body.get("output").cloned().unwrap_or(Value::Null);
            if !output.is_object() {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    "mark_completed requires an output object",
                ));
            }
            if run["status"] == "cancel_requested" {
                finalize_cancel(&st, &id).await?;
            } else {
                let _ = crate::db::execute(
                    &st.pool,
                    "UPDATE workflow_runs SET status = 'running' WHERE id = ? \
                     AND status = 'needs_reconciliation'",
                    &[json!(id)],
                )
                .await;
                complete_claim(&st, &id, &claim, output).await?;
                spawn_workflow_worker(st.clone(), id.clone());
            }
        }
        "mark_failed" => {
            if run["status"] == "cancel_requested" {
                finalize_cancel(&st, &id).await?;
            } else {
                let _ = crate::db::execute(
                    &st.pool,
                    "UPDATE workflow_runs SET status = 'running' WHERE id = ? \
                     AND status = 'needs_reconciliation'",
                    &[json!(id)],
                )
                .await;
                fail_claim(
                    &st,
                    &id,
                    &claim,
                    &agent_failure(
                        "effect_resolved_failed",
                        format!("unknown effect resolved as failed: {note}"),
                        false,
                    ),
                )
                .await?;
                spawn_workflow_worker(st.clone(), id.clone());
            }
        }
        _ => {
            // Explicit retry: preserved attempt, tokens released,
            // next claim is a new attempt.
            let mut conn = begin_run_txn(&st, &id).await?;
            let result = async {
                exec_conn(
                    &st,
                    &mut conn,
                    "UPDATE transition_executions SET status = 'reconciled_retry', \
                     effect_status = 'reconciled_retry', completed_at = ? \
                     WHERE id = ?",
                    &[json!(now_rfc3339()), json!(execution_id)],
                )
                .await?;
                exec_conn(
                    &st,
                    &mut conn,
                    "UPDATE tasks SET status = 'reconciled', completed_at = ? \
                     WHERE id = ?",
                    &[json!(now_rfc3339()), json!(claim.task_id)],
                )
                .await?;
                settle_claim_conn(
                    &st,
                    &mut conn,
                    &id,
                    &claim,
                    "failed",
                    Some(json!({
                        "error_class": "effect_resolved_retry",
                        "message": format!(
                            "unknown effect resolved by operator as retry: {note}"
                        ),
                    })),
                )
                .await?;
                for token in &claim.consumed {
                    exec_conn(
                        &st,
                        &mut conn,
                        "UPDATE workflow_tokens SET state = 'active', \
                         updated_at = ? WHERE id = ?",
                        &[json!(now_rfc3339()), token["id"].clone()],
                    )
                    .await?;
                }
                exec_conn(
                    &st,
                    &mut conn,
                    "UPDATE workflow_runs SET status = 'running' WHERE id = ? \
                     AND status = 'needs_reconciliation'",
                    &[json!(id)],
                )
                .await?;
                Ok::<(), anyhow::Error>(())
            }
            .await;
            match result {
                Ok(()) => commit(&mut conn).await?,
                Err(e) => {
                    rollback(&mut conn).await;
                    return Err(e.into());
                }
            }
            if run["status"] == "cancel_requested" {
                finalize_cancel(&st, &id).await?;
            } else {
                spawn_workflow_worker(st.clone(), id.clone());
            }
        }
    }
    let fresh = owned_run(&st, &owner_id, &id).await?;
    Ok(Json(run_snapshot(&st, &fresh).await?).into_response())
}

fn token_payload(token: &Value) -> Value {
    match &token["payload_json"] {
        Value::Null => json!({}),
        other => other.clone(),
    }
}
fn token_sequence(token: &Value) -> i64 {
    token["provenance_json"]["event_sequence"]
        .as_i64()
        .unwrap_or(0)
}

/// Places reachable from `from` following arcs (excluding `from`).
fn reachable_places(def: &TemplateDefinition, from: &str) -> HashSet<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut stack = vec![from.to_string()];
    while let Some(cur) = stack.pop() {
        for arc in &def.arcs {
            if arc.from == cur && seen.insert(arc.to.clone()) {
                stack.push(arc.to.clone());
            }
        }
    }
    seen
}

async fn claim_next(st: &AppState, run_id: &str) -> anyhow::Result<Step> {
    // Restart recovery (§12): a claim left by a previous process
    // epoch is classified before anything new fires.
    reconcile_stale_run(st, run_id).await?;
    let mut conn = begin_run_txn(st, run_id).await?;
    let result = claim_next_txn(st, &mut conn, run_id).await;
    match result {
        Ok(step) => {
            commit(&mut conn).await?;
            Ok(step)
        }
        Err(e) => {
            rollback(&mut conn).await;
            Err(e)
        }
    }
}

async fn claim_next_txn(
    st: &AppState,
    conn: &mut AnyConnection,
    run_id: &str,
) -> anyhow::Result<Step> {
    let run = fetch_one_conn(
        st,
        conn,
        "SELECT * FROM workflow_runs WHERE id = ?",
        &[json!(run_id)],
    )
    .await?
    .ok_or_else(|| anyhow::anyhow!("workflow run not found"))?;
    let status = run["status"].as_str().unwrap_or("").to_string();
    if matches!(status.as_str(), "completed" | "failed" | "cancelled") {
        return Ok(Step::Terminal);
    }
    // Parked states: a gate decision / resolve command respawns the
    // worker; this driver stops instead of spinning.
    if matches!(status.as_str(), "waiting_gate" | "needs_reconciliation") {
        return Ok(Step::Terminal);
    }
    let revision = fetch_one_conn(
        st,
        conn,
        "SELECT * FROM workflow_template_revisions WHERE id = ?",
        &[run["workflow_template_revision_id"].clone()],
    )
    .await?
    .ok_or_else(|| anyhow::anyhow!("template revision vanished"))?;
    let pinned: TemplateDefinition = serde_json::from_value(revision["definition_json"].clone())?;
    // Runtime graph = pinned revision ∪ accepted expansion overlays
    // in event order (§7.2); replay needs no agent.
    let overlay_rows = fetch_conn(
        st,
        conn,
        "SELECT overlay_json FROM workflow_expansion_overlays \
         WHERE workflow_run_id = ? ORDER BY event_sequence, created_at",
        &[json!(run_id)],
    )
    .await?;
    let overlay_values: Vec<Value> = overlay_rows
        .iter()
        .map(|o| o["overlay_json"].clone())
        .collect();
    let def = merge_definition(&pinned, &overlay_values);
    let tokens = fetch_conn(
        st,
        conn,
        "SELECT * FROM workflow_tokens WHERE workflow_run_id = ? ORDER BY created_at, token_key",
        &[json!(run_id)],
    )
    .await?;
    let executions = fetch_conn(
        st,
        conn,
        "SELECT * FROM transition_executions WHERE workflow_run_id = ? \
         ORDER BY created_at, attempt",
        &[json!(run_id)],
    )
    .await?;

    // Another worker holds a claim (or a live gate wait): observe,
    // don't double-fire. Stale-epoch claims were reconciled above.
    if executions
        .iter()
        .any(|e| matches!(e["status"].as_str(), Some("claimed") | Some("waiting_gate")))
    {
        if status == "cancel_requested" {
            // The owning driver observes the request, propagates it
            // to the agent, and confirms; never confirm early here.
            return Ok(Step::Wait(50));
        }
        return Ok(Step::Wait(50));
    }
    if executions.iter().any(|e| e["status"] == "unknown") {
        return Ok(Step::Terminal);
    }
    if status == "cancel_requested" {
        finalize_cancel_txn(st, conn, &run).await?;
        return Ok(Step::Terminal);
    }

    // Late join inputs: tokens arriving at a place a completed
    // cancel_remaining join already closed. Recorded, never mutating
    // the committed join result (§7.2).
    let mut late: Vec<Value> = Vec::new();
    for token in tokens.iter().filter(|t| t["state"] == "active") {
        let place = token["place_key"].as_str().unwrap_or("");
        for exec in executions.iter().filter(|e| e["status"] == "completed") {
            let cancelled_places = &exec["output_json"]["_cancelled_places"];
            if cancelled_places
                .as_array()
                .map(|a| a.iter().any(|p| p.as_str() == Some(place)))
                .unwrap_or(false)
            {
                late.push(token.clone());
                break;
            }
        }
    }
    if !late.is_empty() {
        for token in &late {
            exec_conn(
                st,
                conn,
                "UPDATE workflow_tokens SET state = 'cancelled', updated_at = ? \
                 WHERE id = ?",
                &[json!(now_rfc3339()), token["id"].clone()],
            )
            .await?;
            append_event(
                st,
                conn,
                &run,
                "LateJoinInputObserved",
                json!({
                    "token_key": token["token_key"],
                    "place_key": token["place_key"],
                }),
                None,
                None,
                None,
            )
            .await?;
        }
        return Ok(Step::Continue);
    }

    let params = run["params_json"].clone();
    let active: Vec<&Value> = tokens.iter().filter(|t| t["state"] == "active").collect();
    // A place can still receive a token if some active token can
    // reach it; otherwise a missing input is terminally failed.
    let can_arrive = |place: &str| -> bool {
        active.iter().any(|t| {
            let from = t["place_key"].as_str().unwrap_or("");
            from != place && reachable_places(&def, from).contains(place)
        })
    };

    let mut wait_ms: Option<u64> = None;
    for transition in &def.transitions {
        let inputs = def.inputs_of(&transition.key);
        let mut outcomes: Vec<ChildOutcome> = Vec::new();
        let mut success_tokens: Vec<(String, Value)> = Vec::new(); // (place, token)
        let mut failed_tokens: Vec<Value> = Vec::new();
        for place in &inputs {
            if let Some(token) = tokens
                .iter()
                .find(|t| t["place_key"] == place.as_str() && t["state"] == "active")
            {
                outcomes.push(ChildOutcome {
                    task_id: token["token_key"].as_str().unwrap_or("").to_string(),
                    sequence: token_sequence(token),
                    status: ChildStatus::Success(token_payload(token)),
                });
                success_tokens.push((place.clone(), token.clone()));
            } else if let Some(token) = tokens.iter().find(|t| {
                t["place_key"] == place.as_str()
                    && matches!(t["state"].as_str(), Some("failed") | Some("cancelled"))
            }) {
                outcomes.push(ChildOutcome {
                    task_id: token["token_key"].as_str().unwrap_or("").to_string(),
                    sequence: token_sequence(token),
                    status: ChildStatus::Failed,
                });
                failed_tokens.push(token.clone());
            } else if can_arrive(place) {
                outcomes.push(ChildOutcome {
                    task_id: place.clone(),
                    sequence: 0,
                    status: ChildStatus::Running,
                });
            } else {
                outcomes.push(ChildOutcome {
                    task_id: place.clone(),
                    sequence: 0,
                    status: ChildStatus::Failed,
                });
            }
        }
        // Best-effort deadline clock: since the first input token.
        let elapsed_ms = match &transition.join {
            JoinPolicyV1::BestEffort {
                deadline_ms: Some(_),
                ..
            } => {
                let first = success_tokens
                    .iter()
                    .map(|(_, t)| t["created_at"].as_str().unwrap_or(""))
                    .min()
                    .unwrap_or("");
                parse_rfc3339_ms(first).map(|t0| (now_ms() - t0).max(0) as u64)
            }
            _ => None,
        };
        let decision = evaluate_join(&transition.join, inputs.len(), &outcomes, elapsed_ms);
        match decision {
            JoinDecision::Pending => {
                if let JoinPolicyV1::BestEffort {
                    deadline_ms: Some(deadline),
                    ..
                } = &transition.join
                {
                    if let Some(elapsed) = elapsed_ms {
                        let remaining = deadline.saturating_sub(elapsed).max(10);
                        wait_ms = Some(wait_ms.map(|w| w.min(remaining)).unwrap_or(remaining));
                    }
                }
                continue;
            }
            JoinDecision::Failed {
                reason,
                cancel_remaining: _,
            } => {
                // Only act once at least one real input token exists;
                // a transition whose inputs can never arrive because
                // an upstream join already resolved is not re-failed.
                if success_tokens.is_empty() && failed_tokens.is_empty() {
                    continue;
                }
                let binding = binding_key(&success_tokens, &failed_tokens);
                if executions.iter().any(|e| {
                    e["transition_key"] == transition.key.as_str()
                        && e["token_binding_key"] == binding.as_str()
                }) {
                    continue;
                }
                record_join_failure(
                    st,
                    conn,
                    &run,
                    &def,
                    transition,
                    &binding,
                    &reason,
                    &success_tokens,
                    &failed_tokens,
                )
                .await?;
                return Ok(Step::Continue);
            }
            JoinDecision::Complete {
                results,
                cancel_remaining,
            } => {
                // Consumed successes: first `results.len()` by
                // accepted sequence for any/quorum; all present for
                // all/best_effort (results already reflects that).
                let mut ordered = success_tokens.clone();
                ordered.sort_by(|a, b| {
                    token_sequence(&a.1)
                        .cmp(&token_sequence(&b.1))
                        .then_with(|| {
                            a.1["token_key"]
                                .as_str()
                                .unwrap_or("")
                                .cmp(b.1["token_key"].as_str().unwrap_or(""))
                        })
                });
                let consumed: Vec<(String, Value)> =
                    ordered.iter().take(results.len()).cloned().collect();
                let binding = binding_key(&consumed, &failed_tokens);
                if executions.iter().any(|e| {
                    e["transition_key"] == transition.key.as_str()
                        && e["token_binding_key"] == binding.as_str()
                        && e["status"] == "completed"
                }) {
                    continue;
                }
                // Guard (§6.3) over params + input/read tokens.
                let mut token_map: HashMap<String, Value> = HashMap::new();
                for (place, token) in &success_tokens {
                    token_map.insert(place.clone(), token_payload(token));
                }
                let mut read_inputs: Vec<(String, Value)> = Vec::new();
                for place in def.read_inputs_of(&transition.key) {
                    if let Some(token) = tokens
                        .iter()
                        .find(|t| t["place_key"] == place.as_str() && t["state"] == "active")
                    {
                        token_map.insert(place.clone(), token_payload(token));
                        read_inputs.push((place, token_payload(token)));
                    }
                }
                let ctx = EvalContext {
                    params: &params,
                    tokens: &token_map,
                };
                if !eval_guard(&transition.guard, &ctx) {
                    record_guard_skip(
                        st,
                        conn,
                        &run,
                        &def,
                        transition,
                        &binding,
                        &consumed,
                        &failed_tokens,
                    )
                    .await?;
                    return Ok(Step::Continue);
                }
                // Claim: execution + task + token claim + events,
                // atomically. Handler runs after this commits.
                if status == "queued" {
                    exec_conn(
                        st,
                        conn,
                        "UPDATE workflow_runs SET status = 'running', \
                         started_at = COALESCE(started_at, ?), \
                         monotonic_started_nanos = \
                           COALESCE(monotonic_started_nanos, ?) \
                         WHERE id = ?",
                        &[
                            json!(now_rfc3339()),
                            json!(monotonic_nanos()),
                            json!(run_id),
                        ],
                    )
                    .await?;
                    append_event(
                        st,
                        conn,
                        &run,
                        "WorkflowRunStarted",
                        json!({"status": "running"}),
                        None,
                        None,
                        None,
                    )
                    .await?;
                }
                let attempt = executions
                    .iter()
                    .filter(|e| {
                        e["transition_key"] == transition.key.as_str()
                            && e["token_binding_key"] == binding.as_str()
                    })
                    .count() as i64
                    + 1;
                let execution_id = new_id();
                let task_id = new_id();
                let now = now_rfc3339();
                // Places closed by a cancel_remaining join, recorded
                // on completion for late-input detection.
                let cancelled_places: Vec<String> = if cancel_remaining {
                    inputs
                        .iter()
                        .filter(|p| !consumed.iter().any(|(cp, _)| cp == *p))
                        .cloned()
                        .collect()
                } else {
                    vec![]
                };
                let depth = transition.args["_depth"].as_u64().unwrap_or(0);
                // Wave R4 queue wait: claim monotonic minus the
                // last-arriving input token's monotonic stamp,
                // same epoch only; otherwise NULL (unknown).
                let claim_mono_ms = monotonic_ms_now();
                let token_monos: Vec<Option<u64>> = consumed
                    .iter()
                    .map(|(_, token)| {
                        let prov = &token["provenance_json"];
                        if prov["process_epoch"].as_str() == Some(process_epoch()) {
                            prov["monotonic_nanos"]
                                .as_str()
                                .and_then(|v| v.parse::<u128>().ok())
                                .map(|ns| (ns / 1_000_000) as u64)
                        } else {
                            None
                        }
                    })
                    .collect();
                let queue_wait_ms: Option<i64> =
                    if !token_monos.is_empty() && token_monos.iter().all(|m| m.is_some()) {
                        let last = token_monos.iter().filter_map(|m| *m).max().unwrap_or(0);
                        Some(claim_mono_ms.saturating_sub(last) as i64)
                    } else if consumed.is_empty() {
                        Some(0)
                    } else {
                        None
                    };
                let queued_at = consumed
                    .iter()
                    .filter_map(|(_, t)| t["created_at"].as_str())
                    .max()
                    .map(str::to_string);
                exec_conn(
                    st,
                    conn,
                    "INSERT INTO transition_executions (id, workflow_run_id, \
                     transition_key, token_binding_key, attempt, status, \
                     handler_key, handler_schema_version, output_json, \
                     claim_epoch, effect_status, depth, \
                     created_at, started_at, queued_at, queue_wait_ms, \
                     process_epoch, monotonic_start_nanos, \
                     timing_provenance, timing_quality) \
                     VALUES (?,?,?,?,?,'claimed',?,?,?,?,'intent',?,?,?,?,?,?,?,?,?)",
                    &[
                        json!(execution_id),
                        json!(run_id),
                        json!(transition.key),
                        json!(binding),
                        json!(attempt),
                        json!(transition.handler_key),
                        json!(transition.handler_schema_version),
                        json!(json!({"_cancelled_places": cancelled_places}).to_string()),
                        json!(process_epoch()),
                        json!(depth),
                        json!(now.clone()),
                        json!(now.clone()),
                        queued_at.clone().map(|v| json!(v)).unwrap_or(Value::Null),
                        queue_wait_ms.map(|v| json!(v)).unwrap_or(Value::Null),
                        json!(process_epoch()),
                        json!(monotonic_nanos()),
                        json!("server_measured"),
                        json!(if queue_wait_ms.is_some() {
                            "measured"
                        } else {
                            "partial_queue_unknown"
                        }),
                    ],
                )
                .await?;
                let handler_inputs: Vec<(String, Value)> =
                    if transition.handler_key == "builtin.join" {
                        consumed
                            .iter()
                            .map(|(place, token)| (place.clone(), token_payload(token)))
                            .collect()
                    } else {
                        inputs
                            .iter()
                            .filter_map(|place| {
                                consumed
                                    .iter()
                                    .find(|(cp, _)| cp == place)
                                    .map(|(cp, token)| (cp.clone(), token_payload(token)))
                            })
                            .collect()
                    };
                let task_kind = match transition.handler_key.as_str() {
                    "raxor.agent_task" => "agent_task",
                    "raxor.subagent_dispatch" => "subagent_dispatch",
                    _ => "deterministic_handler",
                };
                let executor_key = match transition.handler_key.as_str() {
                    "raxor.agent_task" | "raxor.subagent_dispatch" => {
                        crate::acp_executor::ACP_EXECUTOR_KEY.to_string()
                    }
                    other => other.to_string(),
                };
                exec_conn(
                    st,
                    conn,
                    "INSERT INTO tasks (id, workflow_run_id, \
                     transition_execution_id, kind, status, executor_key, \
                     input_json, created_at, started_at, queued_at, \
                     queue_wait_ms, process_epoch, monotonic_start_nanos, \
                     timing_provenance, timing_quality) \
                     VALUES (?,?,?,?, 'running',?,?,?,?,?,?,?,?,?,?)",
                    &[
                        json!(task_id),
                        json!(run_id),
                        json!(execution_id),
                        json!(task_kind),
                        json!(executor_key),
                        json!(json!({
                            "transition_key": transition.key,
                            "inputs": handler_inputs.iter()
                                .map(|(p, v)| json!({"place": p, "payload": v}))
                                .collect::<Vec<_>>(),
                        })
                        .to_string()),
                        json!(now.clone()),
                        json!(now),
                        queued_at.map(|v| json!(v)).unwrap_or(Value::Null),
                        queue_wait_ms.map(|v| json!(v)).unwrap_or(Value::Null),
                        json!(process_epoch()),
                        json!(monotonic_nanos()),
                        json!("server_measured"),
                        json!(if queue_wait_ms.is_some() {
                            "measured"
                        } else {
                            "partial_queue_unknown"
                        }),
                    ],
                )
                .await?;
                // Effects/leases ledger (ADR §12): lease + effect
                // intent commit with the claim, before the handler
                // is invoked outside this transaction.
                {
                    let prior = fetch_one_conn(
                        st,
                        conn,
                        "SELECT COUNT(*) AS n FROM workflow_leases \
                         WHERE token_id = ? AND transition_id = ?",
                        &[
                            json!(lease_token_id(run_id, &binding)),
                            json!(transition.key),
                        ],
                    )
                    .await?;
                    let fencing = prior.and_then(|r| r["n"].as_i64()).unwrap_or(0) + 1;
                    let ttl_secs = transition
                        .timeout_ms
                        .map(|ms| (ms / 1000).max(60) as i64)
                        .unwrap_or(3600);
                    exec_conn(
                        st,
                        conn,
                        "INSERT INTO workflow_leases (id, token_id, \
                         transition_id, owner_id, status, \
                         lease_expires_at, heartbeat_at, attempt, \
                         fencing_epoch, created_at) \
                         VALUES (?,?,?,?,'active',?,?,?,?,?)",
                        &[
                            json!(new_id()),
                            json!(lease_token_id(run_id, &binding)),
                            json!(transition.key),
                            json!(lease_owner()),
                            json!(raxor_core::rfc3339_from_unix(
                                raxor_core::unix_now() + ttl_secs
                            )),
                            json!(now.clone()),
                            json!(attempt),
                            json!(fencing),
                            json!(now.clone()),
                        ],
                    )
                    .await?;
                    let dry = fetch_one_conn(
                        st,
                        conn,
                        "SELECT id FROM workflow_dry_runs \
                         WHERE workflow_run_id = ?",
                        &[json!(run_id)],
                    )
                    .await?
                    .is_some();
                    if !dry {
                        exec_conn(
                            st,
                            conn,
                            "INSERT INTO workflow_effects (id, \
                             idempotency_key, run_id, token_id, \
                             transition_id, attempt, status, \
                             intent_json, lease_owner, started_at, \
                             created_at) \
                             VALUES (?,?,?,?,?,?,'intent',?,?,?,?) \
                             ON CONFLICT(idempotency_key) DO NOTHING",
                            &[
                                json!(new_id()),
                                json!(effect_idempotency_key(
                                    run_id,
                                    &transition.key,
                                    &binding,
                                    attempt
                                )),
                                json!(run_id),
                                json!(binding),
                                json!(transition.key),
                                json!(attempt),
                                json!(json!({
                                    "handler_key": transition.handler_key,
                                    "handler_schema_version":
                                        transition.handler_schema_version,
                                    "effect_class":
                                        effect_class_str(transition),
                                    "execution_id": execution_id,
                                    "task_id": task_id,
                                })
                                .to_string()),
                                json!(lease_owner()),
                                json!(now.clone()),
                                json!(now.clone()),
                            ],
                        )
                        .await?;
                    }
                }
                for (_, token) in &consumed {
                    exec_conn(
                        st,
                        conn,
                        "UPDATE workflow_tokens SET state = 'claimed', \
                         updated_at = ? WHERE id = ?",
                        &[json!(now_rfc3339()), token["id"].clone()],
                    )
                    .await?;
                }
                append_event(
                    st,
                    conn,
                    &run,
                    "TransitionClaimed",
                    json!({
                        "transition_key": transition.key,
                        "attempt": attempt,
                        "token_binding_key": binding,
                    }),
                    None,
                    Some(&execution_id),
                    Some(&task_id),
                )
                .await?;
                append_event(
                    st,
                    conn,
                    &run,
                    "TransitionStarted",
                    json!({
                        "transition_key": transition.key,
                        "handler_key": transition.handler_key,
                        "attempt": attempt,
                    }),
                    None,
                    Some(&execution_id),
                    Some(&task_id),
                )
                .await?;
                return Ok(Step::Claimed(Box::new(Claim {
                    execution_id,
                    task_id,
                    transition: transition.clone(),
                    consumed: consumed.iter().map(|(_, t)| t.clone()).collect(),
                    failed_inputs: failed_tokens,
                    inputs: handler_inputs,
                    read_inputs,
                    attempt,
                })));
            }
        }
    }

    // Nothing claimable: complete, wait for a deadline, or fail
    // visibly (deadlock / failed token at an end place).
    let active_non_end: Vec<&Value> = active
        .iter()
        .filter(|t| !def.is_end(t["place_key"].as_str().unwrap_or("")))
        .cloned()
        .collect();
    let active_end = active
        .iter()
        .any(|t| def.is_end(t["place_key"].as_str().unwrap_or("")));
    if active_end && active_non_end.is_empty() {
        exec_conn(
            st,
            conn,
            "UPDATE workflow_runs SET status = 'completed', completed_at = ? \
             WHERE id = ?",
            &[json!(now_rfc3339()), json!(run_id)],
        )
        .await?;
        finalize_run_timing_conn(st, conn, run_id).await?;
        append_event(
            st,
            conn,
            &run,
            "WorkflowRunCompleted",
            json!({"status": "completed"}),
            None,
            None,
            None,
        )
        .await?;
        return Ok(Step::Terminal);
    }
    if let Some(ms) = wait_ms {
        if !active_non_end.is_empty() {
            return Ok(Step::Wait(ms));
        }
    }
    let reason = if tokens
        .iter()
        .any(|t| t["state"] == "failed" && def.is_end(t["place_key"].as_str().unwrap_or("")))
    {
        "transition_failed"
    } else {
        "no_enabled_transition"
    };
    // Human-readable failure: surface the failed transition's own
    // error message, never a bare {"reason":"transition_failed"}.
    let failed_exec = fetch_one_conn(
        st,
        conn,
        "SELECT transition_key, handler_key, error_class, error_json \
         FROM transition_executions WHERE workflow_run_id = ? \
         AND status IN ('failed','unknown') \
         ORDER BY created_at ASC LIMIT 1",
        &[run["id"].clone()],
    )
    .await
    .ok()
    .flatten();
    let detail = match &failed_exec {
        Some(e) => json!({
            "reason": reason,
            "message": e["error_json"]["message"].as_str()
                .unwrap_or("a workflow transition failed"),
            "transition_key": e["transition_key"],
            "handler_key": e["handler_key"],
            "error_class": e["error_class"],
        }),
        None => json!({"reason": reason, "message":
            if reason == "no_enabled_transition" {
                "workflow stalled: no transition is enabled (check guards, joins and token places)"
            } else { "a workflow transition failed" }}),
    };
    fail_run_txn(st, conn, &run, reason, detail).await?;
    Ok(Step::Terminal)
}

fn binding_key(success: &[(String, Value)], failed: &[Value]) -> String {
    let mut keys: Vec<String> = success
        .iter()
        .filter_map(|(_, t)| t["token_key"].as_str().map(|s| s.to_string()))
        .chain(
            failed
                .iter()
                .filter_map(|t| t["token_key"].as_str().map(|s| s.to_string())),
        )
        .collect();
    keys.sort();
    if keys.is_empty() {
        "empty".to_string()
    } else {
        keys.join("+")
    }
}

#[allow(clippy::too_many_arguments)]
async fn record_join_failure(
    st: &AppState,
    conn: &mut AnyConnection,
    run: &Value,
    def: &TemplateDefinition,
    transition: &TemplateTransition,
    binding: &str,
    reason: &str,
    success_tokens: &[(String, Value)],
    failed_tokens: &[Value],
) -> anyhow::Result<()> {
    let execution_id = new_id();
    let now = now_rfc3339();
    exec_conn(
        st,
        conn,
        "INSERT INTO transition_executions (id, workflow_run_id, \
         transition_key, token_binding_key, attempt, status, handler_key, \
         handler_schema_version, error_class, error_json, created_at, \
         started_at, completed_at) \
         VALUES (?,?,?,?,1,'failed',?,?,'join',?,?,?,?)",
        &[
            json!(execution_id),
            run["id"].clone(),
            json!(transition.key),
            json!(binding),
            json!(transition.handler_key),
            json!(transition.handler_schema_version),
            json!(json!({"reason": reason}).to_string()),
            json!(now.clone()),
            json!(now.clone()),
            json!(now),
        ],
    )
    .await?;
    for (_, token) in success_tokens {
        exec_conn(
            st,
            conn,
            "UPDATE workflow_tokens SET state = 'done', updated_at = ? WHERE id = ?",
            &[json!(now_rfc3339()), token["id"].clone()],
        )
        .await?;
    }
    for token in failed_tokens {
        exec_conn(
            st,
            conn,
            "UPDATE workflow_tokens SET state = 'done', updated_at = ? WHERE id = ?",
            &[json!(now_rfc3339()), token["id"].clone()],
        )
        .await?;
    }
    append_event(
        st,
        conn,
        run,
        "TransitionFailed",
        json!({"transition_key": transition.key, "reason": reason}),
        None,
        Some(&execution_id),
        None,
    )
    .await?;
    route_failure(st, conn, run, def, transition, reason, &execution_id).await
}

#[allow(clippy::too_many_arguments)]
async fn record_guard_skip(
    st: &AppState,
    conn: &mut AnyConnection,
    run: &Value,
    def: &TemplateDefinition,
    transition: &TemplateTransition,
    binding: &str,
    consumed: &[(String, Value)],
    failed_tokens: &[Value],
) -> anyhow::Result<()> {
    let execution_id = new_id();
    let now = now_rfc3339();
    exec_conn(
        st,
        conn,
        "INSERT INTO transition_executions (id, workflow_run_id, \
         transition_key, token_binding_key, attempt, status, handler_key, \
         handler_schema_version, error_class, error_json, created_at, \
         started_at, completed_at) \
         VALUES (?,?,?,?,1,'skipped',?,?,'guard',?,?,?,?)",
        &[
            json!(execution_id),
            run["id"].clone(),
            json!(transition.key),
            json!(binding),
            json!(transition.handler_key),
            json!(transition.handler_schema_version),
            json!(json!({"reason": "guard_not_satisfied"}).to_string()),
            json!(now.clone()),
            json!(now.clone()),
            json!(now),
        ],
    )
    .await?;
    for (_, token) in consumed {
        exec_conn(
            st,
            conn,
            "UPDATE workflow_tokens SET state = 'done', updated_at = ? WHERE id = ?",
            &[json!(now_rfc3339()), token["id"].clone()],
        )
        .await?;
    }
    for token in failed_tokens {
        exec_conn(
            st,
            conn,
            "UPDATE workflow_tokens SET state = 'done', updated_at = ? WHERE id = ?",
            &[json!(now_rfc3339()), token["id"].clone()],
        )
        .await?;
    }
    append_event(
        st,
        conn,
        run,
        "TransitionSkipped",
        json!({"transition_key": transition.key, "reason": "guard_not_satisfied"}),
        None,
        Some(&execution_id),
        None,
    )
    .await?;
    route_failure(
        st,
        conn,
        run,
        def,
        transition,
        "guard_not_satisfied",
        &execution_id,
    )
    .await
}

/// After a transition failure/skip: error_place token if declared,
/// else failed tokens at output places so downstream joins decide;
/// a failed token at an end place fails the run next step.
async fn route_failure(
    st: &AppState,
    conn: &mut AnyConnection,
    run: &Value,
    def: &TemplateDefinition,
    transition: &TemplateTransition,
    reason: &str,
    execution_id: &str,
) -> anyhow::Result<()> {
    if let Some(error_place) = &transition.error_place {
        insert_token(
            st,
            conn,
            run,
            &format!("{}:{}:{}", transition.key, execution_id, error_place),
            error_place,
            "active",
            json!({"error": reason, "transition_key": transition.key}),
            None,
            0,
        )
        .await?;
        return Ok(());
    }
    for place in def.outputs_of(&transition.key) {
        insert_token(
            st,
            conn,
            run,
            &format!("{}:{}:{}", transition.key, execution_id, place),
            &place,
            "failed",
            json!({"error": reason, "transition_key": transition.key}),
            None,
            0,
        )
        .await?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn insert_token(
    st: &AppState,
    conn: &mut AnyConnection,
    run: &Value,
    token_key: &str,
    place_key: &str,
    state: &str,
    payload: Value,
    parent_token_key: Option<&str>,
    event_sequence: i64,
) -> anyhow::Result<()> {
    exec_conn(
        st,
        conn,
        "INSERT INTO workflow_tokens (id, workflow_run_id, token_key, \
         parent_token_key, place_key, state, payload_json, provenance_json, \
         created_at, updated_at) VALUES (?,?,?,?,?,?,?,?,?,?) \
         ON CONFLICT(workflow_run_id, token_key) DO NOTHING",
        &[
            json!(new_id()),
            run["id"].clone(),
            json!(token_key),
            parent_token_key.map(|p| json!(p)).unwrap_or(Value::Null),
            json!(place_key),
            json!(state),
            json!(payload.to_string()),
            json!(json!({
                "event_sequence": event_sequence,
                "process_epoch": process_epoch(),
                "monotonic_nanos": monotonic_nanos(),
            })
            .to_string()),
            json!(now_rfc3339()),
            json!(now_rfc3339()),
        ],
    )
    .await?;
    Ok(())
}

async fn fail_run_txn(
    st: &AppState,
    conn: &mut AnyConnection,
    run: &Value,
    reason: &str,
    detail: Value,
) -> anyhow::Result<()> {
    exec_conn(
        st,
        conn,
        "UPDATE workflow_runs SET status = 'failed', completed_at = ?, \
         failure_json = ? WHERE id = ?",
        &[
            json!(now_rfc3339()),
            json!(detail.to_string()),
            run["id"].clone(),
        ],
    )
    .await?;
    if let Some(run_id) = run["id"].as_str() {
        finalize_run_timing_conn(st, conn, run_id).await?;
    }
    append_event(
        st,
        conn,
        run,
        "WorkflowRunFailed",
        json!({"status": "failed", "reason": reason, "detail": detail}),
        None,
        None,
        None,
    )
    .await?;
    Ok(())
}

async fn complete_claim(
    st: &AppState,
    run_id: &str,
    claim: &Claim,
    output: Value,
) -> anyhow::Result<()> {
    let mut conn = begin_run_txn(st, run_id).await?;
    let result = async {
        let run = fetch_one_conn(
            st,
            &mut conn,
            "SELECT * FROM workflow_runs WHERE id = ?",
            &[json!(run_id)],
        )
        .await?
        .ok_or_else(|| anyhow::anyhow!("run vanished"))?;
        if run["status"] == "cancel_requested" {
            finalize_cancel_txn(st, &mut conn, &run).await?;
            return Ok::<(), anyhow::Error>(());
        }
        let def = load_union_def_conn(st, &mut conn, &run).await?;
        // Preserve _cancelled_places recorded at claim time.
        let exec_row = fetch_one_conn(
            st,
            &mut conn,
            "SELECT output_json FROM transition_executions WHERE id = ?",
            &[json!(claim.execution_id)],
        )
        .await?;
        let cancelled_places = exec_row
            .as_ref()
            .map(|r| r["output_json"]["_cancelled_places"].clone())
            .unwrap_or_else(|| json!([]));
        let mut stored_output = output.clone();
        if let Some(obj) = stored_output.as_object_mut() {
            if cancelled_places
                .as_array()
                .map(|a| !a.is_empty())
                .unwrap_or(false)
            {
                obj.insert("_cancelled_places".into(), cancelled_places);
            }
        }
        let now = now_rfc3339();
        finalize_timing_conn(st, &mut conn, &claim.execution_id, &claim.task_id, None).await?;
        exec_conn(
            st,
            &mut conn,
            "UPDATE transition_executions SET status = 'completed', \
             effect_status = 'completed', \
             output_json = ?, completed_at = ? WHERE id = ?",
            &[
                json!(stored_output.to_string()),
                json!(now.clone()),
                json!(claim.execution_id),
            ],
        )
        .await?;
        exec_conn(
            st,
            &mut conn,
            "UPDATE tasks SET status = 'completed', output_json = ?, \
             completed_at = ? WHERE id = ?",
            &[json!(output.to_string()), json!(now), json!(claim.task_id)],
        )
        .await?;
        settle_claim_conn(
            st,
            &mut conn,
            run_id,
            claim,
            "succeeded",
            Some(output.clone()),
        )
        .await?;
        for token in claim.consumed.iter().chain(claim.failed_inputs.iter()) {
            exec_conn(
                st,
                &mut conn,
                "UPDATE workflow_tokens SET state = 'done', updated_at = ? \
                 WHERE id = ?",
                &[json!(now_rfc3339()), token["id"].clone()],
            )
            .await?;
        }
        let sequence = append_event(
            st,
            &mut conn,
            &run,
            "TransitionCompleted",
            json!({
                "transition_key": claim.transition.key,
                "attempt": claim.attempt,
                "output": output,
            }),
            None,
            Some(&claim.execution_id),
            Some(&claim.task_id),
        )
        .await?;
        append_event(
            st,
            &mut conn,
            &run,
            "TaskCompleted",
            json!({"transition_key": claim.transition.key}),
            None,
            Some(&claim.execution_id),
            Some(&claim.task_id),
        )
        .await?;
        // Token bound (§13): fan-out cannot grow the marking without
        // limit; exceeding it fails the run visibly.
        let count_row = fetch_one_conn(
            st,
            &mut conn,
            "SELECT COUNT(*) AS n FROM workflow_tokens WHERE workflow_run_id = ?",
            &[json!(run_id)],
        )
        .await?;
        let token_count = count_row.and_then(|r| r["n"].as_i64()).unwrap_or(0);
        let outputs = def.outputs_of(&claim.transition.key);
        if token_count + outputs.len() as i64 > def.bounds.max_tokens as i64 {
            fail_run_txn(
                st,
                &mut conn,
                &run,
                "max_tokens_exceeded",
                json!({"reason": "max_tokens_exceeded", "max_tokens": def.bounds.max_tokens}),
            )
            .await?;
            return Ok(());
        }
        let parent = claim.consumed.first().and_then(|t| t["token_key"].as_str());
        // Dynamic expansion (§7.4): overlay + GraphExpanded event +
        // child input tokens commit atomically with completion; the
        // pinned revision is never mutated. Tokens flow to child
        // inputs instead of the planning transition's output places
        // (the overlay join produces there).
        if let Some(overlay) = output.get("_expansion").filter(|o| o.is_object()) {
            let expansion_id = overlay["expansion_id"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            let child_inputs = overlay["child_inputs"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if token_count + child_inputs.len() as i64 > def.bounds.max_tokens as i64 {
                fail_run_txn(
                    st,
                    &mut conn,
                    &run,
                    "max_tokens_exceeded",
                    json!({"reason": "max_tokens_exceeded",
                           "max_tokens": def.bounds.max_tokens}),
                )
                .await?;
                return Ok(());
            }
            let seq = append_event(
                st,
                &mut conn,
                &run,
                "GraphExpanded",
                json!({
                    "expansion_id": expansion_id,
                    "parent_transition_key": claim.transition.key,
                    "parent_transition_execution_id": claim.execution_id,
                    "depth": overlay["depth"],
                    "added_nodes": overlay["added_nodes"],
                    "children": overlay["children"],
                }),
                None,
                Some(&claim.execution_id),
                Some(&claim.task_id),
            )
            .await?;
            exec_conn(
                st,
                &mut conn,
                "INSERT INTO workflow_expansion_overlays (id, workflow_run_id, \
                 expansion_id, parent_transition_execution_id, schema_version, \
                 overlay_json, provenance_json, event_sequence, created_at) \
                 VALUES (?,?,?,?,?,?,?,?,?) \
                 ON CONFLICT(workflow_run_id, expansion_id) DO NOTHING",
                &[
                    json!(new_id()),
                    json!(run_id),
                    json!(expansion_id),
                    json!(claim.execution_id),
                    json!(EXPANSION_SCHEMA),
                    json!(overlay.to_string()),
                    json!(json!({
                        "task_id": claim.task_id,
                        "provider_run_id": output["provider_run_id"],
                        "depth": overlay["depth"],
                    })
                    .to_string()),
                    json!(seq),
                    json!(now_rfc3339()),
                ],
            )
            .await?;
            for child in &child_inputs {
                let place = child["place"].as_str().unwrap_or_default();
                insert_token(
                    st,
                    &mut conn,
                    &run,
                    &format!("{}:{}:{}", claim.transition.key, claim.execution_id, place),
                    place,
                    "active",
                    child["payload"].clone(),
                    parent,
                    seq,
                )
                .await?;
            }
            return Ok(());
        }
        for place in &outputs {
            insert_token(
                st,
                &mut conn,
                &run,
                &format!("{}:{}:{}", claim.transition.key, claim.execution_id, place),
                place,
                "active",
                output.clone(),
                parent,
                sequence,
            )
            .await?;
        }
        Ok(())
    }
    .await;
    match result {
        Ok(()) => {
            commit(&mut conn).await?;
            // Leaf metric (idempotent by execution id); a metric
            // failure never fails the settled transition.
            crate::telemetry::record_workflow_leaf_metric(
                st,
                run_id,
                &claim.execution_id,
                &claim.task_id,
                &claim.transition.handler_key,
                claim.attempt,
                "completed",
                Some(&output),
                None,
            )
            .await;
            Ok(())
        }
        Err(e) => {
            rollback(&mut conn).await;
            Err(e)
        }
    }
}

/// Returns Some(backoff_ms) when a retry was scheduled.
async fn fail_claim(
    st: &AppState,
    run_id: &str,
    claim: &Claim,
    failure: &HandlerFailure,
) -> anyhow::Result<Option<u64>> {
    let mut conn = begin_run_txn(st, run_id).await?;
    let result = async {
        let run = fetch_one_conn(
            st,
            &mut conn,
            "SELECT * FROM workflow_runs WHERE id = ?",
            &[json!(run_id)],
        )
        .await?
        .ok_or_else(|| anyhow::anyhow!("run vanished"))?;
        if run["status"] == "cancel_requested" {
            finalize_cancel_txn(st, &mut conn, &run).await?;
            return Ok::<Option<u64>, anyhow::Error>(None);
        }
        let def = load_union_def_conn(st, &mut conn, &run).await?;
        let now = now_rfc3339();
        exec_conn(
            st,
            &mut conn,
            "UPDATE transition_executions SET status = 'failed', \
             error_class = ?, error_json = ?, completed_at = ? WHERE id = ?",
            &[
                json!(failure.error_class),
                json!(json!({
                    "error_class": failure.error_class,
                    "message": failure.message,
                    "retryable": failure.retryable,
                })
                .to_string()),
                json!(now.clone()),
                json!(claim.execution_id),
            ],
        )
        .await?;
        exec_conn(
            st,
            &mut conn,
            "UPDATE tasks SET status = 'failed', error_json = ?, \
             completed_at = ? WHERE id = ?",
            &[
                json!(json!({
                    "error_class": failure.error_class,
                    "message": failure.message,
                })
                .to_string()),
                json!(now),
                json!(claim.task_id),
            ],
        )
        .await?;
        settle_claim_conn(
            st,
            &mut conn,
            run_id,
            claim,
            "failed",
            Some(json!({
                "error_class": failure.error_class,
                "message": failure.message,
                "retryable": failure.retryable,
            })),
        )
        .await?;
        append_event(
            st,
            &mut conn,
            &run,
            "TransitionFailed",
            json!({
                "transition_key": claim.transition.key,
                "attempt": claim.attempt,
                "error_class": failure.error_class,
                "message": failure.message,
            }),
            None,
            Some(&claim.execution_id),
            Some(&claim.task_id),
        )
        .await?;
        if failure.error_class == "gate_denied" {
            // Declared denial branch (§15.10): route_failure below
            // sends the token to error_place or failure tokens.
            append_event(
                st,
                &mut conn,
                &run,
                "GateDeniedBranch",
                json!({
                    "transition_key": claim.transition.key,
                    "error_place": claim.transition.error_place,
                }),
                None,
                Some(&claim.execution_id),
                Some(&claim.task_id),
            )
            .await?;
        }
        let retryable = failure.retryable
            && (claim.transition.handler_pin.is_some()
                || lookup_handler(
                    &claim.transition.handler_key,
                    claim.transition.handler_schema_version,
                )
                .map(|spec| spec.retryable_error_classes.contains(&failure.error_class))
                .unwrap_or(false));
        if retryable && claim.attempt < claim.transition.retry.max_attempts as i64 {
            // Prior attempt preserved; tokens return for a new attempt.
            for token in &claim.consumed {
                exec_conn(
                    st,
                    &mut conn,
                    "UPDATE workflow_tokens SET state = 'active', \
                     updated_at = ? WHERE id = ?",
                    &[json!(now_rfc3339()), token["id"].clone()],
                )
                .await?;
            }
            let backoff = (claim.transition.retry.backoff_ms
                << (claim.attempt - 1).clamp(0, 4) as u32)
                .min(30_000);
            finalize_timing_conn(
                st,
                &mut conn,
                &claim.execution_id,
                &claim.task_id,
                Some(backoff as i64),
            )
            .await?;
            append_event(
                st,
                &mut conn,
                &run,
                "TransitionRetryScheduled",
                json!({
                    "transition_key": claim.transition.key,
                    "attempt": claim.attempt,
                    "next_attempt": claim.attempt + 1,
                    "backoff_ms": backoff,
                }),
                None,
                Some(&claim.execution_id),
                Some(&claim.task_id),
            )
            .await?;
            return Ok(Some(backoff));
        }
        for token in claim.consumed.iter().chain(claim.failed_inputs.iter()) {
            exec_conn(
                st,
                &mut conn,
                "UPDATE workflow_tokens SET state = 'done', updated_at = ? \
                 WHERE id = ?",
                &[json!(now_rfc3339()), token["id"].clone()],
            )
            .await?;
        }
        finalize_timing_conn(st, &mut conn, &claim.execution_id, &claim.task_id, None).await?;
        route_failure(
            st,
            &mut conn,
            &run,
            &def,
            &claim.transition,
            &failure.error_class,
            &claim.execution_id,
        )
        .await?;
        Ok(None)
    }
    .await;
    match result {
        Ok(backoff) => {
            commit(&mut conn).await?;
            crate::telemetry::record_workflow_leaf_metric(
                st,
                run_id,
                &claim.execution_id,
                &claim.task_id,
                &claim.transition.handler_key,
                claim.attempt,
                "failed",
                None,
                Some(&failure.error_class),
            )
            .await;
            Ok(backoff)
        }
        Err(e) => {
            rollback(&mut conn).await;
            Err(e)
        }
    }
}

async fn finalize_cancel(st: &AppState, run_id: &str) -> anyhow::Result<()> {
    let mut conn = begin_run_txn(st, run_id).await?;
    let result = async {
        let run = fetch_one_conn(
            st,
            &mut conn,
            "SELECT * FROM workflow_runs WHERE id = ?",
            &[json!(run_id)],
        )
        .await?
        .ok_or_else(|| anyhow::anyhow!("run vanished"))?;
        finalize_cancel_txn(st, &mut conn, &run).await
    }
    .await;
    match result {
        Ok(()) => commit(&mut conn).await,
        Err(e) => {
            rollback(&mut conn).await;
            Err(e)
        }
    }
}

async fn finalize_cancel_txn(
    st: &AppState,
    conn: &mut AnyConnection,
    run: &Value,
) -> anyhow::Result<()> {
    let status = run["status"].as_str().unwrap_or("");
    if matches!(status, "completed" | "failed" | "cancelled") {
        return Ok(());
    }
    let now = now_rfc3339();
    // Children whose effect state is unknown stay unknown in the
    // record even though the run's cancellation is confirmed: the
    // confirmation says no new work fires and in-flight work was
    // observed terminal or recorded unknown, never assumed stopped.
    let unknown_children = fetch_conn(
        st,
        conn,
        "SELECT id FROM transition_executions WHERE workflow_run_id = ? \
         AND status = 'unknown'",
        &[run["id"].clone()],
    )
    .await?
    .iter()
    .map(|e| e["id"].clone())
    .collect::<Vec<_>>();
    // R4: finalize timing for in-flight executions before the
    // bulk cancel updates below.
    let inflight = fetch_conn(
        st,
        conn,
        "SELECT e.id AS execution_id, t.id AS task_id \
         FROM transition_executions e \
         LEFT JOIN tasks t ON t.transition_execution_id = e.id \
           AND t.parent_task_id IS NULL \
         WHERE e.workflow_run_id = ? \
           AND e.status IN ('claimed', 'waiting_gate')",
        &[run["id"].clone()],
    )
    .await?;
    for row in &inflight {
        if let (Some(eid), Some(tid)) = (row["execution_id"].as_str(), row["task_id"].as_str()) {
            finalize_timing_conn(st, conn, eid, tid, None).await?;
        }
    }
    exec_conn(
        st,
        conn,
        "UPDATE workflow_tokens SET state = 'cancelled', updated_at = ? \
         WHERE workflow_run_id = ? AND state IN ('active', 'claimed')",
        &[json!(now.clone()), run["id"].clone()],
    )
    .await?;
    exec_conn(
        st,
        conn,
        "UPDATE transition_executions SET status = 'cancelled', \
         effect_status = 'cancelled', completed_at = ? \
         WHERE workflow_run_id = ? AND status IN ('claimed', 'waiting_gate')",
        &[json!(now.clone()), run["id"].clone()],
    )
    .await?;
    exec_conn(
        st,
        conn,
        "UPDATE tasks SET status = 'cancelled', completed_at = ? \
         WHERE workflow_run_id = ? \
         AND status IN ('queued', 'running', 'waiting_gate', 'cancel_requested')",
        &[json!(now.clone()), run["id"].clone()],
    )
    .await?;
    exec_conn(
        st,
        conn,
        "UPDATE runs SET status = 'cancelled', completed_at = ? \
         WHERE workflow_run_id = ? \
         AND status IN ('queued', 'running', 'waiting_gate', 'cancel_requested')",
        &[json!(now.clone()), run["id"].clone()],
    )
    .await?;
    exec_conn(
        st,
        conn,
        "UPDATE tool_calls SET status = 'cancelled', completed_at = ? \
         WHERE workflow_run_id = ? \
         AND status IN ('queued', 'pending', 'in_progress', 'running', \
                        'cancel_requested')",
        &[json!(now.clone()), run["id"].clone()],
    )
    .await?;
    exec_conn(
        st,
        conn,
        "UPDATE approvals SET status = 'cancelled', decided_at = ? \
         WHERE workflow_run_id = ? AND status = 'pending'",
        &[json!(now.clone()), run["id"].clone()],
    )
    .await?;
    exec_conn(
        st,
        conn,
        "UPDATE elicitations SET status = 'cancelled', action = 'cancel', \
         answered_at = ? WHERE workflow_run_id = ? AND status = 'pending'",
        &[json!(now.clone()), run["id"].clone()],
    )
    .await?;
    // Ledger: in-flight intents settle as failed/cancelled and
    // active leases release; already-unknown effects stay unknown
    // for operator resolution (never assumed stopped).
    exec_conn(
        st,
        conn,
        "UPDATE workflow_effects SET status = 'failed', \
         result_json = ?, completed_at = ? \
         WHERE run_id = ? AND status = 'intent'",
        &[
            json!(json!({"error_class": "cancelled",
                "message": "workflow run cancelled"})
            .to_string()),
            json!(now.clone()),
            run["id"].clone(),
        ],
    )
    .await?;
    exec_conn(
        st,
        conn,
        "UPDATE workflow_leases SET status = 'released' \
         WHERE status = 'active' AND token_id IN \
           (SELECT ? || ':' || token_binding_key \
            FROM transition_executions WHERE workflow_run_id = ?)",
        &[run["id"].clone(), run["id"].clone()],
    )
    .await?;
    exec_conn(
        st,
        conn,
        "UPDATE workflow_runs SET status = 'cancelled', completed_at = ?, \
         cancel_confirmed_at = ? WHERE id = ?",
        &[json!(now.clone()), json!(now), run["id"].clone()],
    )
    .await?;
    if let Some(run_id) = run["id"].as_str() {
        finalize_run_timing_conn(st, conn, run_id).await?;
    }
    append_event(
        st,
        conn,
        run,
        "WorkflowRunCancelled",
        json!({
            "status": "cancelled",
            "cancellation": "confirmed",
            "unknown_child_execution_ids": unknown_children,
        }),
        None,
        None,
        None,
    )
    .await?;
    Ok(())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Parse our RFC3339 millisecond timestamps to unix ms.
fn parse_rfc3339_ms(s: &str) -> Option<i64> {
    // Format: YYYY-MM-DDTHH:MM:SS.mmmZ
    let bytes = s.as_bytes();
    if bytes.len() < 20 {
        return None;
    }
    let num = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (h, mi, sec) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    let ms = if s.get(19..20) == Some(".") {
        num(20, 23).unwrap_or(0)
    } else {
        0
    };
    // Days-from-civil (Howard Hinnant), inverse of raxor-core's.
    let y_adj = if mo <= 2 { y - 1 } else { y };
    let era = y_adj.div_euclid(400);
    let yoe = y_adj.rem_euclid(400);
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(((days * 24 + h) * 3600 + mi * 60 + sec) * 1000 + ms)
}

// ---------- conversation conversion proposals (§6.2/§8.1/§15.13) ----------
//
// `ProposeWorkflowFromConversation`: an explicit source scope
// (prompt unit / branch / selected messages+parts) is resolved from
// persisted messages/parts, hashed, and compiled deterministically
// (or an untrusted LLM draft is validated against that scope). The
// proposal is a reviewed draft only — never executable. Explicit
// publish creates an immutable template revision; only that
// revision can be instantiated by `create_run`. Definition
// lifecycle events are append-only and sequenced per proposal:
// Proposed -> Validated|Rejected -> (Revised)* -> Published.

use raxor_workflow::conversion::{
    compile_deterministic_with_handlers, validate_llm_draft_with_handlers, CompiledProposal,
    ResolvedSource, SourceMessage, SourcePart,
};

pub(crate) fn proposal_view(row: &Value) -> Value {
    json!({
        "id": row["id"],
        "proposal_id": row["id"],
        "type": "workflow_proposal",
        "executable": false,
        "conversation_id": row["conversation_id"],
        "branch_id": row["branch_id"],
        "name": row["name"],
        "source_kind": row["source_kind"],
        "scope_kind": row["scope_kind"],
        "source_scope": row["source_scope_json"],
        "source_hash": row["source_hash"],
        "definition": row["definition_json"],
        "definition_hash": row["definition_hash"],
        "classifications": row["classifications_json"],
        "executors": row["executors_json"],
        "permissions": row["permissions_json"],
        "warnings": row["warnings_json"],
        "validation_errors": row["validation_errors_json"],
        "status": row["status"],
        "event_cursor": row["event_sequence"],
        "workflow_template_id": row["workflow_template_id"],
        "workflow_template_revision_id": row["workflow_template_revision_id"],
        // RSI R3: proposal kind + enhancement target/diff.
        "proposal_kind": row["proposal_kind"],
        "target_template_id": row["target_template_id"],
        "target_revision_id": row["target_revision_id"],
        "diff": row["diff_json"],
        "pattern_candidate_id": row["pattern_candidate_id"],
        "created_at": row["created_at"],
        "updated_at": row["updated_at"],
        "published_at": row["published_at"],
    })
}

pub(crate) async fn owned_proposal(
    st: &AppState,
    owner_id: &str,
    id: &str,
) -> Result<Value, ApiError> {
    fetch_one(
        &st.pool,
        "SELECT * FROM workflow_proposals WHERE id = ? AND owner_id = ?",
        &[json!(id), json!(owner_id)],
    )
    .await?
    .ok_or_else(|| not_found("workflow proposal"))
}

/// Append a definition-lifecycle event inside the caller's
/// transaction, allocating sequence from the proposal counter.
#[allow(clippy::too_many_arguments)]
async fn append_definition_event(
    st: &AppState,
    conn: &mut AnyConnection,
    proposal_id: &str,
    conversation_id: &str,
    kind: &str,
    payload: Value,
    actor_id: &str,
) -> anyhow::Result<i64> {
    exec_conn(
        st,
        conn,
        "UPDATE workflow_proposals SET event_sequence = event_sequence + 1 \
         WHERE id = ?",
        &[json!(proposal_id)],
    )
    .await?;
    let row = fetch_one_conn(
        st,
        conn,
        "SELECT event_sequence FROM workflow_proposals WHERE id = ?",
        &[json!(proposal_id)],
    )
    .await?
    .ok_or_else(|| anyhow::anyhow!("workflow proposal vanished"))?;
    let sequence = row["event_sequence"].as_i64().unwrap_or(0);
    exec_conn(
        st,
        conn,
        "INSERT INTO workflow_definition_events (event_id, proposal_id, \
         sequence, kind, schema_version, payload_json, source, actor_id, \
         correlation_id, conversation_id, process_epoch, monotonic_nanos, \
         created_at) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)",
        &[
            json!(new_id()),
            json!(proposal_id),
            json!(sequence),
            json!(kind),
            json!(EVENT_SCHEMA),
            json!(payload.to_string()),
            json!("workflow"),
            json!(actor_id),
            json!(proposal_id),
            json!(conversation_id),
            json!(process_epoch()),
            json!(monotonic_nanos()),
            json!(now_rfc3339()),
        ],
    )
    .await?;
    Ok(sequence)
}

pub(crate) fn message_text(row: &Value) -> String {
    let content = &row["content_json"];
    if let Some(t) = content["text"].as_str() {
        return t.to_string();
    }
    if let Some(t) = content.as_str() {
        return t.to_string();
    }
    String::new()
}

fn source_message(row: &Value, selected_parts: Option<&HashSet<usize>>) -> SourceMessage {
    let parts_json = row["parts_json"].as_array().cloned().unwrap_or_default();
    let parts: Vec<SourcePart> = parts_json
        .into_iter()
        .enumerate()
        .filter(|(i, _)| selected_parts.map(|s| s.contains(i)).unwrap_or(true))
        .map(|(index, part)| SourcePart { index, part })
        .collect();
    // Selected-parts scope: unselected assistant text must not leak
    // back in as the final answer via content_json.
    let text = if selected_parts.is_some()
        && row["role"] == "assistant"
        && !row["parts_json"]
            .as_array()
            .map(|a| a.is_empty())
            .unwrap_or(true)
        && !parts.iter().any(|p| p.part["type"] == "text")
    {
        String::new()
    } else {
        message_text(row)
    };
    SourceMessage {
        id: row["id"].as_str().unwrap_or_default().to_string(),
        role: row["role"].as_str().unwrap_or_default().to_string(),
        branch_id: row["branch_id"].as_str().map(|s| s.to_string()),
        run_id: row["run_id"].as_str().map(|s| s.to_string()),
        sequence: row["sequence"].as_i64().unwrap_or(0),
        text,
        parts,
    }
}

/// Resolve the explicit source scope. Excluded branches/messages
/// are never silently included (§6.2); unknown ids are errors, not
/// dropped. Scope forms:
/// - {"kind":"prompt_unit","message_id":<user msg>} — that prompt
///   plus following messages until the next user message (same
///   branch lineage rows in sequence order).
/// - {"kind":"branch","branch_id":<id|null>} — all messages whose
///   branch matches (NULL branch = "main" legacy lineage).
/// - {"kind":"selected","message_ids":[...],
///   "parts":[{"message_id":..,"part_index":..}]} — exactly those
///   messages; when `parts` is present, only those parts of the
///   named messages (messages without listed parts keep text only).
pub(crate) async fn resolve_source_scope(
    st: &AppState,
    conversation_id: &str,
    scope: &Value,
) -> Result<ResolvedSource, ApiError> {
    let conversation = fetch_one(
        &st.pool,
        "SELECT * FROM conversations WHERE id = ?",
        &[json!(conversation_id)],
    )
    .await?
    .ok_or_else(|| not_found("conversation"))?;
    let rows = fetch_all(
        &st.pool,
        "SELECT * FROM messages WHERE conversation_id = ? \
         ORDER BY sequence, created_at, id LIMIT 2000",
        &[json!(conversation_id)],
    )
    .await?;
    let kind = scope["kind"].as_str().unwrap_or("");
    let bad_scope = |m: &str| err(StatusCode::BAD_REQUEST, m.to_string());
    let (branch_id, messages): (Option<String>, Vec<SourceMessage>) = match kind {
        "prompt_unit" => {
            let message_id = scope["message_id"]
                .as_str()
                .ok_or_else(|| bad_scope("scope.message_id is required for prompt_unit"))?;
            let start = rows
                .iter()
                .position(|r| r["id"] == message_id)
                .ok_or_else(|| bad_scope("scope.message_id is not in this conversation"))?;
            if rows[start]["role"] != "user" {
                return Err(bad_scope("prompt_unit scope must start at a user message"));
            }
            let branch = rows[start]["branch_id"].as_str().map(|s| s.to_string());
            let mut unit = vec![source_message(&rows[start], None)];
            for row in &rows[start + 1..] {
                if row["role"] == "user" {
                    break;
                }
                // Same lineage only: a forked branch's replies are
                // not silently included in this prompt unit.
                let row_branch = row["branch_id"].as_str().map(|s| s.to_string());
                if row_branch != branch && row_branch.is_some() && branch.is_some() {
                    continue;
                }
                unit.push(source_message(row, None));
            }
            (branch, unit)
        }
        "branch" => {
            let wanted = scope
                .get("branch_id")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .or_else(|| {
                    conversation["active_branch_id"]
                        .as_str()
                        .map(|s| s.to_string())
                });
            let messages = rows
                .iter()
                .filter(|r| {
                    let b = r["branch_id"].as_str();
                    match (&wanted, b) {
                        (None, None) => true,
                        (None, Some("main")) => true,
                        (Some(w), Some(b)) => w == b,
                        (Some(w), None) => w == "main",
                        _ => false,
                    }
                })
                .map(|r| source_message(r, None))
                .collect::<Vec<_>>();
            if messages.is_empty() {
                return Err(bad_scope("branch scope matched no messages"));
            }
            (wanted, messages)
        }
        "selected" => {
            let ids: Vec<String> = scope["message_ids"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            if ids.is_empty() || ids.len() > 500 {
                return Err(bad_scope("scope.message_ids must list 1..=500 messages"));
            }
            let mut part_selection: HashMap<String, HashSet<usize>> = HashMap::new();
            let has_parts = scope.get("parts").is_some_and(|p| !p.is_null());
            if has_parts {
                let parts = scope["parts"]
                    .as_array()
                    .ok_or_else(|| bad_scope("scope.parts must be an array"))?;
                for p in parts {
                    let mid = p["message_id"]
                        .as_str()
                        .ok_or_else(|| bad_scope("scope.parts entries need message_id"))?;
                    let idx = p["part_index"]
                        .as_u64()
                        .ok_or_else(|| bad_scope("scope.parts entries need part_index"))?
                        as usize;
                    if !ids.iter().any(|i| i == mid) {
                        return Err(bad_scope(
                            "scope.parts message_id must be in scope.message_ids",
                        ));
                    }
                    part_selection
                        .entry(mid.to_string())
                        .or_default()
                        .insert(idx);
                }
            }
            let mut messages = Vec::new();
            for id in &ids {
                let row = rows
                    .iter()
                    .find(|r| r["id"] == id.as_str())
                    .ok_or_else(|| {
                        bad_scope("scope.message_ids contains a message outside this conversation")
                    })?;
                if has_parts {
                    let empty = HashSet::new();
                    let selected = part_selection.get(id).unwrap_or(&empty);
                    // Validate selected indexes exist; never drop silently.
                    let available = row["parts_json"].as_array().map(|a| a.len()).unwrap_or(0);
                    if selected.iter().any(|i| *i >= available) {
                        return Err(bad_scope(
                            "scope.parts part_index is outside the message's parts",
                        ));
                    }
                    messages.push(source_message(row, Some(selected)));
                } else {
                    messages.push(source_message(row, None));
                }
            }
            let branch = messages.first().and_then(|m| m.branch_id.clone());
            (branch, messages)
        }
        _ => {
            return Err(bad_scope(
                "scope.kind must be prompt_unit, branch, or selected",
            ))
        }
    };
    Ok(ResolvedSource {
        conversation_id: conversation_id.to_string(),
        branch_id,
        scope_kind: kind.to_string(),
        messages,
    })
}

pub(crate) struct ProposalDraft {
    pub(crate) compiled: Option<CompiledProposal>,
    pub(crate) errors: Vec<TemplateError>,
    pub(crate) source_kind: &'static str,
}

/// RSI R3 proposal metadata: kind + enhancement target/diff or
/// mined-pattern link. Default = plain new-template proposal.
#[derive(Default, Clone)]
pub(crate) struct ProposalMeta {
    pub(crate) kind: &'static str,
    pub(crate) target_template_id: Option<String>,
    pub(crate) target_revision_id: Option<String>,
    pub(crate) diff: Option<Value>,
    pub(crate) pattern_candidate_id: Option<String>,
}

impl ProposalMeta {
    pub(crate) fn new_template() -> Self {
        Self {
            kind: "new_template",
            ..Default::default()
        }
    }
}

pub(crate) async fn compile_proposal(
    st: &AppState,
    owner_id: &str,
    source: &ResolvedSource,
    body: &Value,
) -> Result<ProposalDraft, ApiError> {
    // Conversion prefers existing script handlers from the owner's
    // current registries over agent tasks.
    let current = crate::handler_registry::current_registered(st, owner_id).await?;
    if let Some(draft) = body.get("llm_draft").filter(|v| !v.is_null()) {
        // Untrusted authoring input: validated deterministically,
        // errors listed on the proposal, never executed as-is.
        return Ok(
            match validate_llm_draft_with_handlers(source, draft, &current) {
                Ok(compiled) => ProposalDraft {
                    compiled: Some(compiled),
                    errors: vec![],
                    source_kind: "llm_draft",
                },
                Err(errors) => ProposalDraft {
                    compiled: None,
                    errors,
                    source_kind: "llm_draft",
                },
            },
        );
    }
    let profile_id = body["profile_id"].as_str();
    Ok(
        match compile_deterministic_with_handlers(source, profile_id, &current) {
            Ok(compiled) => ProposalDraft {
                compiled: Some(compiled),
                errors: vec![],
                source_kind: "deterministic",
            },
            Err(errors) => ProposalDraft {
                compiled: None,
                errors,
                source_kind: "deterministic",
            },
        },
    )
}

/// Persist proposal + Proposed + Validated/Rejected events in one
/// transaction. Invalid drafts are still recorded (status
/// `rejected`, errors listed) so review can see exactly why.
pub(crate) async fn insert_proposal(
    st: &AppState,
    owner_id: &str,
    name: &str,
    source: &ResolvedSource,
    draft: &ProposalDraft,
    meta: &ProposalMeta,
) -> Result<Value, ApiError> {
    let id = new_id();
    let now = now_rfc3339();
    let status = if draft.compiled.is_some() {
        "validated"
    } else {
        "rejected"
    };
    let (definition_json, definition_hash, classifications, executors, permissions, warnings) =
        match &draft.compiled {
            Some(c) => (
                json!(serde_json::to_string(&c.definition).unwrap_or_default()),
                json!(template_content_hash(&c.definition)),
                json!(serde_json::to_string(&c.classifications).unwrap_or_default()),
                json!(serde_json::to_string(&c.executors).unwrap_or_default()),
                json!(serde_json::to_string(&c.permissions).unwrap_or_default()),
                json!(serde_json::to_string(&c.warnings).unwrap_or_default()),
            ),
            None => (
                Value::Null,
                Value::Null,
                json!("[]"),
                json!("[]"),
                json!("[]"),
                json!("[]"),
            ),
        };
    let mut conn = begin_txn(st).await?;
    let result = async {
        exec_conn(
            st,
            &mut conn,
            "INSERT INTO workflow_proposals (id, owner_id, conversation_id, \
             branch_id, name, source_kind, scope_kind, source_scope_json, \
             source_hash, definition_json, definition_hash, \
             classifications_json, executors_json, permissions_json, \
             warnings_json, validation_errors_json, status, created_by, \
             created_at, updated_at, proposal_kind, target_template_id, \
             target_revision_id, diff_json, pattern_candidate_id) \
             VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            &[
                json!(id),
                json!(owner_id),
                json!(source.conversation_id),
                source
                    .branch_id
                    .as_ref()
                    .map(|b| json!(b))
                    .unwrap_or(Value::Null),
                json!(name),
                json!(draft.source_kind),
                json!(source.scope_kind),
                json!(source.scope_record().to_string()),
                json!(source.content_hash()),
                definition_json,
                definition_hash,
                classifications,
                executors,
                permissions,
                warnings,
                json!(serde_json::to_string(&draft.errors).unwrap_or_default()),
                json!(status),
                json!(owner_id),
                json!(now.clone()),
                json!(now),
                json!(if meta.kind.is_empty() {
                    "new_template"
                } else {
                    meta.kind
                }),
                meta.target_template_id
                    .as_ref()
                    .map(|v| json!(v))
                    .unwrap_or(Value::Null),
                meta.target_revision_id
                    .as_ref()
                    .map(|v| json!(v))
                    .unwrap_or(Value::Null),
                meta.diff
                    .as_ref()
                    .map(|v| json!(v.to_string()))
                    .unwrap_or(Value::Null),
                meta.pattern_candidate_id
                    .as_ref()
                    .map(|v| json!(v))
                    .unwrap_or(Value::Null),
            ],
        )
        .await?;
        append_definition_event(
            st,
            &mut conn,
            &id,
            &source.conversation_id,
            "WorkflowDefinitionProposed",
            json!({
                "proposal_id": id, "source_kind": draft.source_kind,
                "proposal_kind": if meta.kind.is_empty() { "new_template" } else { meta.kind },
                "target_template_id": meta.target_template_id,
                "scope_kind": source.scope_kind,
                "source_hash": source.content_hash(),
                "message_ids": source.message_ids(),
                "executable": false,
            }),
            owner_id,
        )
        .await?;
        let (kind, payload) = if draft.compiled.is_some() {
            (
                "WorkflowDefinitionValidated",
                json!({"proposal_id": id, "executable": false}),
            )
        } else {
            (
                "WorkflowDefinitionRejected",
                json!({
                    "proposal_id": id,
                    "validation_errors": draft.errors,
                    "executable": false,
                }),
            )
        };
        append_definition_event(
            st,
            &mut conn,
            &id,
            &source.conversation_id,
            kind,
            payload,
            owner_id,
        )
        .await?;
        fetch_one_conn(
            st,
            &mut conn,
            "SELECT * FROM workflow_proposals WHERE id = ?",
            &[json!(id)],
        )
        .await
    }
    .await;
    match result {
        Ok(Some(row)) => {
            commit(&mut conn).await?;
            Ok(row)
        }
        Ok(None) => {
            rollback(&mut conn).await;
            Err(err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "proposal insert failed",
            ))
        }
        Err(e) => {
            rollback(&mut conn).await;
            Err(e.into())
        }
    }
}

/// POST /api/v1/workflow-proposals — ProposeWorkflowFromConversation
/// {conversation_id, name?, scope, profile_id?, llm_draft?}.
/// Creates a non-executable proposal; validation errors are listed
/// on it (status `rejected`) instead of failing the command, so the
/// review UI can show them. Scope/conversation errors are 400/404.
pub async fn propose_workflow(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let conversation_id = body["conversation_id"]
        .as_str()
        .ok_or_else(|| err(StatusCode::BAD_REQUEST, "conversation_id is required"))?;
    let scope = body
        .get("scope")
        .ok_or_else(|| err(StatusCode::BAD_REQUEST, "scope is required"))?;
    let source = resolve_source_scope(&st, conversation_id, scope).await?;
    let name = body["name"]
        .as_str()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s.chars().count() <= 200)
        .unwrap_or_else(|| "Workflow from conversation".to_string());
    let draft = compile_proposal(&st, &owner_id, &source, &body).await?;
    let row = insert_proposal(
        &st,
        &owner_id,
        &name,
        &source,
        &draft,
        &ProposalMeta::new_template(),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(proposal_view(&row))).into_response())
}

pub async fn list_proposals(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let rows = if let Some(conv) = q.get("conversation_id") {
        fetch_all(
            &st.pool,
            "SELECT * FROM workflow_proposals WHERE owner_id = ? \
             AND conversation_id = ? ORDER BY created_at DESC LIMIT 200",
            &[json!(owner_id), json!(conv)],
        )
        .await?
    } else {
        fetch_all(
            &st.pool,
            "SELECT * FROM workflow_proposals WHERE owner_id = ? \
             ORDER BY created_at DESC LIMIT 200",
            &[json!(owner_id)],
        )
        .await?
    };
    Ok(Json(json!({
        "items": rows.iter().map(proposal_view).collect::<Vec<_>>()
    }))
    .into_response())
}

pub async fn get_proposal(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let row = owned_proposal(&st, &owner_id, &id).await?;
    let events = fetch_all(
        &st.pool,
        "SELECT * FROM workflow_definition_events WHERE proposal_id = ? \
         ORDER BY sequence",
        &[json!(id)],
    )
    .await?;
    let mut view = proposal_view(&row);
    view["events"] = json!(events
        .iter()
        .map(|e| json!({
            "event_id": e["event_id"], "sequence": e["sequence"],
            "kind": e["kind"], "schema_version": e["schema_version"],
            "payload": e["payload_json"], "source": e["source"],
            "actor_id": e["actor_id"], "correlation_id": e["correlation_id"],
            "conversation_id": e["conversation_id"],
            "recorded_at": e["created_at"],
        }))
        .collect::<Vec<_>>());
    Ok(Json(view).into_response())
}

/// Rebuild a scope command from a proposal's persisted scope
/// record (ids only), so the exact source scope can be
/// re-resolved against current persisted messages. Used by
/// revise and by Wave C autonomous conversion (expected-output
/// capture must read the same scope the proposal was built from).
pub(crate) fn scope_command_from_record(record: &Value) -> Value {
    match record["kind"].as_str().unwrap_or("") {
        "prompt_unit" => json!({
            "kind": "prompt_unit",
            "message_id": record["message_ids"][0],
        }),
        "branch" => json!({
            "kind": "branch", "branch_id": record["branch_id"],
        }),
        _ => json!({
            "kind": "selected",
            "message_ids": record["message_ids"],
            "parts": record["part_refs"].as_array().map(|refs| {
                refs.iter().map(|r| json!({
                    "message_id": r["message_id"],
                    "part_index": r["part_index"],
                })).collect::<Vec<_>>()
            }),
        }),
    }
}

/// POST /api/v1/workflow-proposals/{id}/revise {scope?,
/// profile_id?, llm_draft?, name?} — re-resolve the scope (default:
/// the persisted scope record) against current persisted messages,
/// recompile/revalidate, and append WorkflowDefinitionRevised +
/// Validated/Rejected. Published proposals are immutable: revising
/// one is 409 (publish creates a new template; edit via a new
/// proposal/revision instead).
pub async fn revise_proposal(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let view = revise_proposal_inner(&st, &owner_id, &id, &body).await?;
    Ok(Json(view).into_response())
}

/// Revise core shared with Wave C autonomous repair (the reviser
/// proposes an `llm_draft`; it is validated exactly like a manual
/// revise, never executed as-is).
pub(crate) async fn revise_proposal_inner(
    st: &AppState,
    owner_id: &str,
    id: &str,
    body: &Value,
) -> Result<Value, ApiError> {
    let st = st.clone();
    let owner_id = owner_id.to_string();
    let id = id.to_string();
    let body = body.clone();
    let existing = owned_proposal(&st, &owner_id, &id).await?;
    if existing["status"] == "published" {
        return Err(err(
            StatusCode::CONFLICT,
            "published proposal is immutable; create a new proposal",
        ));
    }
    if existing["proposal_kind"] == "pattern" && body.get("llm_draft").is_none() {
        // A mined-pattern proposal's definition is synthesized from
        // the sequence, not compiled from the scope; recompiling
        // from the scope would silently replace it. An explicit
        // llm_draft edit is still allowed.
        return Err(err(
            StatusCode::CONFLICT,
            "pattern proposal cannot be recompiled from its scope;              edit it via llm_draft or re-propose from the pattern candidate",
        ));
    }
    let conversation_id = existing["conversation_id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let scope = match body.get("scope").filter(|v| !v.is_null()) {
        Some(s) => s.clone(),
        None => scope_command_from_record(&existing["source_scope_json"]),
    };
    let source = resolve_source_scope(&st, &conversation_id, &scope).await?;
    let draft = compile_proposal(&st, &owner_id, &source, &body).await?;
    let status = if draft.compiled.is_some() {
        "validated"
    } else {
        "rejected"
    };
    let name = body["name"]
        .as_str()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s.chars().count() <= 200)
        .unwrap_or_else(|| existing["name"].as_str().unwrap_or("Workflow").to_string());
    let (definition_json, definition_hash, classifications, executors, permissions, warnings) =
        match &draft.compiled {
            Some(c) => (
                json!(serde_json::to_string(&c.definition).unwrap_or_default()),
                json!(template_content_hash(&c.definition)),
                json!(serde_json::to_string(&c.classifications).unwrap_or_default()),
                json!(serde_json::to_string(&c.executors).unwrap_or_default()),
                json!(serde_json::to_string(&c.permissions).unwrap_or_default()),
                json!(serde_json::to_string(&c.warnings).unwrap_or_default()),
            ),
            None => (
                Value::Null,
                Value::Null,
                json!("[]"),
                json!("[]"),
                json!("[]"),
                json!("[]"),
            ),
        };
    let old_hash = existing["source_hash"].clone();
    // RSI R3: an enhancement proposal's diff tracks the target's
    // latest published revision after every revise/repair.
    let (diff_value, target_revision_value) = if existing["proposal_kind"] == "enhancement" {
        match (
            existing["target_template_id"].as_str(),
            draft.compiled.as_ref(),
        ) {
            (Some(tid), Some(compiled)) => {
                let target = latest_published_revision(&st, tid).await?;
                match target {
                    Some(rev) => (
                        json!(raxor_workflow::r3::definition_diff(
                            &rev["definition_json"],
                            &serde_json::to_value(&compiled.definition).unwrap_or_default(),
                        )
                        .to_string()),
                        rev["id"].clone(),
                    ),
                    None => (
                        existing["diff_json"].clone(),
                        existing["target_revision_id"].clone(),
                    ),
                }
            }
            _ => (
                existing["diff_json"].clone(),
                existing["target_revision_id"].clone(),
            ),
        }
    } else {
        (
            existing["diff_json"].clone(),
            existing["target_revision_id"].clone(),
        )
    };
    let diff_bind = if diff_value.is_string() || diff_value.is_null() {
        diff_value
    } else {
        json!(diff_value.to_string())
    };
    let mut conn = begin_txn(&st).await?;
    let result = async {
        exec_conn(
            &st,
            &mut conn,
            "UPDATE workflow_proposals SET name = ?, branch_id = ?, \
             source_kind = ?, scope_kind = ?, source_scope_json = ?, \
             source_hash = ?, definition_json = ?, definition_hash = ?, \
             classifications_json = ?, executors_json = ?, \
             permissions_json = ?, warnings_json = ?, \
             validation_errors_json = ?, status = ?, updated_at = ?, \
             diff_json = ?, target_revision_id = ? \
             WHERE id = ? AND status != 'published'",
            &[
                json!(name),
                source
                    .branch_id
                    .as_ref()
                    .map(|b| json!(b))
                    .unwrap_or(Value::Null),
                json!(draft.source_kind),
                json!(source.scope_kind),
                json!(source.scope_record().to_string()),
                json!(source.content_hash()),
                definition_json,
                definition_hash,
                classifications,
                executors,
                permissions,
                warnings,
                json!(serde_json::to_string(&draft.errors).unwrap_or_default()),
                json!(status),
                json!(now_rfc3339()),
                diff_bind,
                target_revision_value,
                json!(id),
            ],
        )
        .await?;
        append_definition_event(
            &st,
            &mut conn,
            &id,
            &conversation_id,
            "WorkflowDefinitionRevised",
            json!({
                "proposal_id": id, "source_kind": draft.source_kind,
                "previous_source_hash": old_hash,
                "source_hash": source.content_hash(),
                "executable": false,
            }),
            &owner_id,
        )
        .await?;
        let (kind, payload) = if draft.compiled.is_some() {
            (
                "WorkflowDefinitionValidated",
                json!({"proposal_id": id, "executable": false}),
            )
        } else {
            (
                "WorkflowDefinitionRejected",
                json!({
                    "proposal_id": id,
                    "validation_errors": draft.errors,
                    "executable": false,
                }),
            )
        };
        append_definition_event(
            &st,
            &mut conn,
            &id,
            &conversation_id,
            kind,
            payload,
            &owner_id,
        )
        .await?;
        fetch_one_conn(
            &st,
            &mut conn,
            "SELECT * FROM workflow_proposals WHERE id = ?",
            &[json!(id)],
        )
        .await
    }
    .await;
    match result {
        Ok(Some(row)) => {
            commit(&mut conn).await?;
            Ok(proposal_view(&row))
        }
        Ok(None) => {
            rollback(&mut conn).await;
            Err(not_found("workflow proposal"))
        }
        Err(e) => {
            rollback(&mut conn).await;
            Err(e.into())
        }
    }
}

/// Latest published revision row of a template, if any.
pub(crate) async fn latest_published_revision(
    st: &AppState,
    template_id: &str,
) -> Result<Option<Value>, ApiError> {
    Ok(fetch_one(
        &st.pool,
        "SELECT * FROM workflow_template_revisions \
         WHERE workflow_template_id = ? AND status = 'published' \
         ORDER BY revision DESC LIMIT 1",
        &[json!(template_id)],
    )
    .await?)
}

/// RSI R3 enhancement publish gate: equivalence evidence is
/// required, same as autonomous conversion, plus at least one
/// held-out variant input that also passed, all against the exact
/// current definition hash. Evidence may arrive with the publish
/// call (autonomous loop) or from a prior verified autonomous run
/// of this proposal. Returns the evidence to record in provenance.
async fn enhancement_evidence(
    st: &AppState,
    proposal: &Value,
    extra_provenance: Option<&Value>,
) -> Result<Value, ApiError> {
    if proposal["diff_json"]["identical"] == json!(true) {
        return Err(err(
            StatusCode::CONFLICT,
            "enhancement proposal is identical to the current published              revision; there is nothing to publish",
        ));
    }
    let check = |evidence: &Value| -> bool {
        evidence["verdict"] == "pass"
            && evidence["definition_hash"] == proposal["definition_hash"]
            && evidence["held_out_pass"] == json!(true)
            && evidence["held_out_variants"]
                .as_array()
                .is_some_and(|v| !v.is_empty() && v.iter().all(|x| x["verdict"] == "pass"))
    };
    if let Some(evidence) = extra_provenance {
        if check(evidence) {
            return Ok(evidence.clone());
        }
        return Err(err(
            StatusCode::CONFLICT,
            "enhancement publish requires an equivalence pass including              held-out variant inputs against the current definition;              the supplied evidence does not show one",
        ));
    }
    let rows = fetch_all(
        &st.pool,
        "SELECT evidence_json FROM workflow_autonomous_conversions \
         WHERE proposal_id = ? AND status IN ('published', 'verified') \
         ORDER BY created_at DESC LIMIT 20",
        &[proposal["id"].clone()],
    )
    .await?;
    for row in &rows {
        if check(&row["evidence_json"]) {
            return Ok(row["evidence_json"].clone());
        }
    }
    Err(err(
        StatusCode::CONFLICT,
        "enhancement proposals cannot be published manually without          equivalence evidence: run autonomous conversion with at least          one held_out_variants entry (params + expected output) and          publish on its pass, so the revision is proven against the          source chat and a held-out input, not just reviewed",
    ))
}

/// POST /api/v1/workflow-proposals/{id}/publish
/// {acknowledge_review_flags?: bool, template_id?: string} —
/// explicit publication (§6.2): re-validates the exact stored
/// definition + hash, refuses rejected proposals and unacknowledged
/// review flags, then creates an immutable published revision
/// (new template, or a new revision of `template_id`) carrying the
/// conversion provenance. The proposal itself stays non-executable.
pub async fn publish_proposal(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let view = publish_proposal_inner(&st, &owner_id, &id, &body, None).await?;
    Ok(Json(view).into_response())
}

/// Publish core shared with Wave C autonomous conversion. Manual
/// publish stays available without an equivalence pass, but the
/// response then carries `equivalence_warning` (Wave C: autonomous
/// publish happens only on a pass, with the evidence merged into
/// the revision provenance via `extra_provenance`).
pub(crate) async fn publish_proposal_inner(
    st: &AppState,
    owner_id: &str,
    id: &str,
    body: &Value,
    extra_provenance: Option<Value>,
) -> Result<Value, ApiError> {
    let st = st.clone();
    let owner_id = owner_id.to_string();
    let id = id.to_string();
    let body = body.clone();
    let proposal = owned_proposal(&st, &owner_id, &id).await?;
    if proposal["status"] == "published" {
        // Idempotent re-publish returns the pinned revision.
        return Ok(proposal_view(&proposal));
    }
    if proposal["status"] != "validated" {
        return Err(err(
            StatusCode::CONFLICT,
            format!(
                "proposal is {}; only a validated proposal can be published: {}",
                proposal["status"].as_str().unwrap_or("unknown"),
                proposal["validation_errors_json"]
            ),
        ));
    }
    let review_flags: Vec<Value> = proposal["classifications_json"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter(|c| c["requires_user_review"] == json!(true))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    if !review_flags.is_empty() && body["acknowledge_review_flags"] != json!(true) {
        return Err(err(
            StatusCode::CONFLICT,
            format!(
                "review flags must be acknowledged before publish \
                 (acknowledge_review_flags=true): {}",
                Value::Array(review_flags)
            ),
        ));
    }
    let current = crate::handler_registry::current_registered(&st, &owner_id).await?;
    let mut def = parse_template_with_handlers(&proposal["definition_json"], &current)
        .map_err(typed_errors)?;
    if template_content_hash(&def) != proposal["definition_hash"].as_str().unwrap_or("") {
        return Err(err(
            StatusCode::CONFLICT,
            "stored proposal definition does not match its content hash",
        ));
    }
    // Auto-pin any script transition the proposal left unpinned
    // from the current registry; explicit stale pins were already
    // rejected by the parse above.
    crate::handler_registry::auto_pin(&mut def, &current)?;
    validate_template_with_handlers(&def, &current).map_err(typed_errors)?;
    // RSI R2 publish gate (also covers autonomous publish, which
    // shares this core).
    let analysis = analysis_gate(&st, &owner_id, &def).await?;
    // RSI R3: enhancement proposals publish only with equivalence
    // evidence (incl. held-out variants) and only as a revision of
    // their target template.
    let is_enhancement = proposal["proposal_kind"] == "enhancement";
    let enhancement_ev = if is_enhancement {
        Some(enhancement_evidence(&st, &proposal, extra_provenance.as_ref()).await?)
    } else {
        None
    };
    let mut provenance = json!({
        "source": "conversation_conversion",
        "proposal_id": id,
        "source_kind": proposal["source_kind"],
        "source_scope": proposal["source_scope_json"],
        "source_hash": proposal["source_hash"],
        "classifications": proposal["classifications_json"],
        "review_flags_acknowledged": !review_flags.is_empty(),
        "static_analysis": serde_json::to_value(&analysis.summary)
            .unwrap_or_default(),
    });
    if let Some(extra) = &extra_provenance {
        provenance["autonomous_conversion"] = extra.clone();
    }
    provenance["proposal_kind"] = proposal["proposal_kind"].clone();
    if is_enhancement {
        provenance["enhancement"] = json!({
            "target_template_id": proposal["target_template_id"],
            "target_revision_id": proposal["target_revision_id"],
            "diff": proposal["diff_json"],
            "equivalence_evidence": enhancement_ev,
        });
        if provenance.get("autonomous_conversion").is_none() {
            provenance["autonomous_conversion"] = enhancement_ev.clone().unwrap_or_default();
        }
    }
    if proposal["proposal_kind"] == "pattern" {
        provenance["pattern_candidate_id"] = proposal["pattern_candidate_id"].clone();
    }
    let template_id = match body["template_id"].as_str() {
        Some(tid) => {
            if is_enhancement && proposal["target_template_id"].as_str() != Some(tid) {
                return Err(err(
                    StatusCode::CONFLICT,
                    "enhancement proposal is bound to its target template;                      it publishes as a revision of that template only",
                ));
            }
            owned_template_mutable(&st, &owner_id, tid).await?;
            tid.to_string()
        }
        None if is_enhancement => {
            let tid = proposal["target_template_id"]
                .as_str()
                .ok_or_else(|| {
                    err(
                        StatusCode::CONFLICT,
                        "enhancement proposal has no target template",
                    )
                })?
                .to_string();
            owned_template_mutable(&st, &owner_id, &tid).await?;
            tid
        }
        None => {
            let tid = new_id();
            let now = now_rfc3339();
            crate::db::execute(
                &st.pool,
                "INSERT INTO workflow_templates (id, owner_id, name, \
                 description, created_at, updated_at) VALUES (?,?,?,?,?,?)",
                &[
                    json!(tid),
                    json!(owner_id),
                    proposal["name"].clone(),
                    json!(format!(
                        "Converted from conversation {} (proposal {})",
                        proposal["conversation_id"].as_str().unwrap_or(""),
                        id
                    )),
                    json!(now.clone()),
                    json!(now),
                ],
            )
            .await?;
            tid
        }
    };
    let revision = insert_revision(&st, &template_id, &owner_id, &def, true, &provenance).await?;
    let revision_id = revision["id"].as_str().unwrap_or_default().to_string();
    let mut conn = begin_txn(&st).await?;
    let result = async {
        exec_conn(
            &st,
            &mut conn,
            "UPDATE workflow_proposals SET status = 'published', \
             workflow_template_id = ?, workflow_template_revision_id = ?, \
             published_at = ?, updated_at = ? WHERE id = ?",
            &[
                json!(template_id),
                json!(revision_id),
                json!(now_rfc3339()),
                json!(now_rfc3339()),
                json!(id),
            ],
        )
        .await?;
        append_definition_event(
            &st,
            &mut conn,
            &id,
            proposal["conversation_id"].as_str().unwrap_or_default(),
            "WorkflowDefinitionPublished",
            json!({
                "proposal_id": id,
                "workflow_template_id": template_id,
                "workflow_template_revision_id": revision_id,
                "definition_hash": proposal["definition_hash"],
                "source_hash": proposal["source_hash"],
            }),
            &owner_id,
        )
        .await?;
        fetch_one_conn(
            &st,
            &mut conn,
            "SELECT * FROM workflow_proposals WHERE id = ?",
            &[json!(id)],
        )
        .await
    }
    .await;
    match result {
        Ok(Some(row)) => {
            commit(&mut conn).await?;
            let mut view = proposal_view(&row);
            view["revision"] = revision;
            if extra_provenance.is_none() && !is_enhancement {
                // Manual publish without a Wave C equivalence pass
                // for this exact definition: allowed, never silent.
                let pass = fetch_one(
                    &st.pool,
                    "SELECT id FROM workflow_autonomous_conversions \
                     WHERE proposal_id = ? AND status = 'published' \
                     LIMIT 1",
                    &[json!(id)],
                )
                .await
                .ok()
                .flatten();
                if pass.is_none() {
                    view["equivalence_warning"] = json!(
                        "published manually without an autonomous-conversion \
                         equivalence pass (dry-run + compare against the source \
                         chat); the converted workflow was not proven to \
                         reproduce the chat output"
                    );
                }
            }
            Ok(view)
        }
        Ok(None) => {
            rollback(&mut conn).await;
            Err(not_found("workflow proposal"))
        }
        Err(e) => {
            rollback(&mut conn).await;
            Err(e.into())
        }
    }
}

// ---------- Wave R6: export / import (templates + executable runs) ----------

pub const TEMPLATE_EXPORT_SCHEMA: &str = "raxor.workflow-template-export/v1";
pub const RUN_EXPORT_SCHEMA: &str = "raxor.workflow-run-export/v1";

/// Split a field name into word segments across camelCase,
/// snake_case and kebab-case, so `x-api-key`, `authToken` and
/// `private-key` are recognised. Segment-aware, so `input_tokens`,
/// `token_key`, `tokenCount` and `public_key` survive.
fn export_key_segments(key: &str) -> Vec<String> {
    let mut spaced = String::new();
    let chars: Vec<char> = key.chars().collect();
    for (i, c) in chars.iter().enumerate() {
        if i > 0 && c.is_ascii_uppercase() {
            let prev = chars[i - 1];
            let next_lower = chars.get(i + 1).is_some_and(|n| n.is_ascii_lowercase());
            if prev.is_ascii_lowercase()
                || prev.is_ascii_digit()
                || (prev.is_ascii_uppercase() && next_lower)
            {
                spaced.push(' ');
            }
        }
        spaced.push(*c);
    }
    spaced
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_ascii_lowercase())
        .collect()
}

fn is_credential_export_key(key: &str) -> bool {
    let seg = export_key_segments(key);
    // `secret_ref` / `secretRef` are references, not secrets.
    if seg.last().is_some_and(|w| w == "ref") {
        return false;
    }
    let has = |w: &str| seg.iter().any(|x| x == w);
    let adjacent = |a: &str, b: &str| seg.windows(2).any(|w| w[0] == a && w[1] == b);
    if has("password")
        || has("passwd")
        || has("secret")
        || has("credential")
        || has("credentials")
        || has("authorization")
        || has("cookie")
        || has("bearer")
        || has("apikey")
    {
        return true;
    }
    if adjacent("api", "key")
        || adjacent("private", "key")
        || adjacent("signing", "key")
        || adjacent("encryption", "key")
    {
        return true;
    }
    // Trailing `token` is a credential; leading `token` is a metric.
    seg.last().is_some_and(|w| w == "token")
}

/// Redact credential values embedded in free text (env dumps,
/// headers, URLs, PEM blocks, known token prefixes). Best-effort:
/// an export still carries full run history, treat it as private.
fn redact_export_string(text: &str) -> String {
    let mut out = text.to_string();
    // PEM private-key blocks.
    while let Some(b) = out.find("PRIVATE KEY-----") {
        let Some(begin) = out[..b].rfind("-----BEGIN") else {
            break;
        };
        let Some(end_rel) = out[b..].find("-----END") else {
            break;
        };
        let end_start = b + end_rel;
        let Some(close_rel) = out[end_start..].find("-----") else {
            break;
        };
        // close of the END line is the second ----- run
        let after = end_start + close_rel + 5;
        let Some(final_rel) = out[after..].find("-----") else {
            break;
        };
        out.replace_range(begin..after + final_rel + 5, "[redacted]");
    }
    // URL userinfo: scheme://user:pass@host
    {
        let bytes: Vec<char> = out.chars().collect();
        let mut res = String::new();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i..].starts_with(&[':', '/', '/']) {
                res.push_str("://");
                i += 3;
                let start = i;
                let mut j = i;
                while j < bytes.len() && !bytes[j].is_whitespace() && bytes[j] != '/' {
                    if bytes[j] == '@' {
                        break;
                    }
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == '@' && j > start {
                    res.push_str("[redacted]@");
                    i = j + 1;
                    continue;
                }
                continue;
            }
            res.push(bytes[i]);
            i += 1;
        }
        out = res;
    }
    // Header / assignment values and known token prefixes.
    const KEYWORDS: &[&str] = &[
        "authorization",
        "x-api-key",
        "api_key",
        "api-key",
        "apikey",
        "client_secret",
        "client-secret",
        "secret",
        "password",
        "passwd",
        "access_token",
        "refresh_token",
        "auth_token",
        "private_key",
        "private-key",
        "set-cookie",
        "cookie",
        "bearer",
        "basic",
    ];
    const PREFIXES: &[&str] = &[
        "github_pat_",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "sk-proj-",
        "sk-",
        "AKIA",
        "AIza",
        "npm_",
    ];
    let lower = out.to_ascii_lowercase();
    let chars: Vec<char> = out.chars().collect();
    let lchars: Vec<char> = lower.chars().collect();
    let mut res = String::new();
    let mut i = 0;
    while i < chars.len() {
        // Known token prefix at a word boundary.
        let mut matched_prefix = false;
        for pre in PREFIXES {
            let pc: Vec<char> = pre.chars().collect();
            if lchars[i..].starts_with(
                &pc.iter()
                    .map(|c| c.to_ascii_lowercase())
                    .collect::<Vec<_>>()[..],
            ) && (i == 0 || !chars[i - 1].is_ascii_alphanumeric())
            {
                let mut j = i + pc.len();
                while j < chars.len()
                    && (chars[j].is_ascii_alphanumeric() || matches!(chars[j], '_' | '-' | '.'))
                {
                    j += 1;
                }
                if j - i >= pc.len() + 8 {
                    res.push_str("[redacted]");
                    i = j;
                    matched_prefix = true;
                    break;
                }
            }
        }
        if matched_prefix {
            continue;
        }
        // JWT.
        if lchars[i..].starts_with(&['e', 'y', 'j'])
            && (i == 0 || !chars[i - 1].is_ascii_alphanumeric())
        {
            let mut j = i;
            while j < chars.len()
                && (chars[j].is_ascii_alphanumeric() || matches!(chars[j], '_' | '-' | '.'))
            {
                j += 1;
            }
            let tok: String = chars[i..j].iter().collect();
            if tok.matches('.').count() == 2 && tok.len() > 30 {
                res.push_str("[redacted]");
                i = j;
                continue;
            }
        }
        // Keyword followed by : / = / whitespace, then a value.
        let mut handled = false;
        for kw in KEYWORDS {
            let kc: Vec<char> = kw.chars().collect();
            if !lchars[i..].starts_with(&kc[..]) {
                continue;
            }
            // keyword may be a suffix of a longer name (APCA_API_SECRET_KEY=)
            let after_kw = i + kc.len();
            // allow trailing name chars before the separator, e.g. SECRET_KEY
            let mut sep = after_kw;
            while sep < chars.len()
                && (chars[sep].is_ascii_alphanumeric() || matches!(chars[sep], '_' | '-' | '.'))
            {
                sep += 1;
            }
            let mut v = sep;
            while v < chars.len() && matches!(chars[v], ' ' | '\t' | '"' | '\'') {
                v += 1;
            }
            let is_sep = v < chars.len() && matches!(chars[v], ':' | '=');
            let bare = matches!(*kw, "bearer" | "basic") && sep == after_kw && v > sep;
            if !is_sep && !bare {
                continue;
            }
            if is_sep {
                v += 1;
                while v < chars.len() && matches!(chars[v], ' ' | '\t' | '"' | '\'') {
                    v += 1;
                }
                // skip a scheme word: Authorization: Bearer <value>
                for scheme in ["bearer", "basic", "token"] {
                    let sc: Vec<char> = scheme.chars().collect();
                    if lchars[v..].starts_with(&sc[..]) {
                        let mut w = v + sc.len();
                        while w < chars.len() && matches!(chars[w], ' ' | '\t') {
                            w += 1;
                        }
                        if w > v + sc.len() {
                            v = w;
                        }
                        break;
                    }
                }
            }
            if v >= chars.len() || chars[v].is_whitespace() {
                continue;
            }
            let mut j = v;
            while j < chars.len()
                && !chars[j].is_whitespace()
                && !matches!(chars[j], ',' | ';' | '}' | '"' | '\'')
            {
                j += 1;
            }
            if j == v {
                continue;
            }
            // copy through the separator, redact the value
            res.extend(&chars[i..v]);
            res.push_str("[redacted]");
            i = j;
            handled = true;
            break;
        }
        if handled {
            continue;
        }
        res.push(chars[i]);
        i += 1;
    }
    res
}

/// Redact credential-shaped fields and embedded credential values
/// recursively. `secret_ref` references and token-count fields
/// (`input_tokens`, `token_key`, …) are kept. Best-effort only:
/// exports carry full history and stay private artefacts.
pub fn redact_export(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = Map::new();
            for (key, val) in map {
                out.insert(
                    key.clone(),
                    if is_credential_export_key(key) {
                        json!("[redacted]")
                    } else {
                        redact_export(val)
                    },
                );
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(redact_export).collect()),
        Value::String(s) => Value::String(redact_export_string(s)),
        other => other.clone(),
    }
}

/// GET /api/v1/workflow-templates/{id}/export
pub async fn export_template(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let template = owned_template(&st, &owner_id, &id).await?;
    let view = template_view(&st, template).await?;
    let revision = view["latest_published_revision"].clone();
    if revision.is_null() {
        return Err(err(
            StatusCode::CONFLICT,
            "template has no published revision to export",
        ));
    }
    Ok(Json(redact_export(&json!({
        "schema": TEMPLATE_EXPORT_SCHEMA,
        "exported_at": now_rfc3339(),
        "template": {
            "id": view["id"],
            "name": view["name"],
            "description": view["description"],
        },
        "revision": {
            "id": revision["id"],
            "revision": revision["revision"],
            "content_hash": revision["content_hash"],
            "definition": revision["definition_json"],
        },
    })))
    .into_response())
}

/// POST /api/v1/workflow-templates/import — accepts a template
/// export (or a run export, importing its template) and publishes
/// it as a new template owned by the caller.
pub async fn import_template(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let export = body.get("export").cloned().unwrap_or_else(|| body.clone());
    // Template import validates against builtin + current script
    // handlers (explicit stale pins rejected; create_template
    // auto-pins any omitted pin).
    let current = crate::handler_registry::current_registered(&st, &owner_id).await?;
    let (name, definition) = parse_export_template(&export, &current)?;
    create_template(
        State(st),
        identity,
        Json(json!({
            "name": name,
            "definition": definition,
            "publish": true,
            "provenance": {"source": "workflow_export_import"},
        })),
    )
    .await
}

fn parse_export_template(
    export: &Value,
    extra: &[RegisteredHandler],
) -> Result<(String, Value), ApiError> {
    let schema = export["schema"].as_str().unwrap_or("");
    if schema != TEMPLATE_EXPORT_SCHEMA && schema != RUN_EXPORT_SCHEMA {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!("unsupported export schema {schema:?}"),
        ));
    }
    let name = export["template"]["name"]
        .as_str()
        .unwrap_or("Imported workflow")
        .to_string();
    let definition = export["revision"]["definition"].clone();
    if definition.is_null() {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "export carries no template definition",
        ));
    }
    // Validate before any row is created.
    let def = parse_template_with_handlers(&definition, extra).map_err(typed_errors)?;
    if let Some(hash) = export["revision"]["content_hash"].as_str() {
        if template_content_hash(&def) != hash {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "export definition does not match its content hash",
            ));
        }
    }
    Ok((name, definition))
}

/// GET /api/v1/workflow-runs/{id}/export — self-contained JSON:
/// pinned template definition + run snapshot (tokens, executions,
/// tasks, events, usage, timing, resources, admission, anchors),
/// credential-shaped fields redacted.
pub async fn export_run(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let run = owned_run(&st, &owner_id, &id).await?;
    let snapshot = run_snapshot(&st, &run).await?;
    let template = owned_template(
        &st,
        &owner_id,
        run["workflow_template_id"].as_str().unwrap_or(""),
    )
    .await?;
    let events = fetch_all(
        &st.pool,
        "SELECT * FROM workflow_events WHERE workflow_run_id = ? \
         ORDER BY sequence",
        &[json!(id)],
    )
    .await?;
    let mut snapshot = snapshot;
    if let Some(obj) = snapshot.as_object_mut() {
        obj.insert("events".into(), json!(events));
    }
    Ok(Json(redact_export(&json!({
        "schema": RUN_EXPORT_SCHEMA,
        "exported_at": now_rfc3339(),
        "template": {
            "id": template["id"],
            "name": template["name"],
            "description": template["description"],
        },
        "revision": {
            "id": run["workflow_template_revision_id"],
            "revision": run["template_revision"],
            "content_hash": run["template_hash"],
            "definition": snapshot["pinned_definition"],
        },
        "run": snapshot,
        "provenance": {
            "source_run_id": id,
            "source_conversation_id": run["conversation_id"],
            "note": "import creates a read-only historical run record; \
                     no effect is replayed",
        },
    })))
    .into_response())
}

async fn insert_row_conn(
    st: &AppState,
    conn: &mut AnyConnection,
    table: &str,
    columns: &[&str],
    row: &Value,
    overrides: &Map<String, Value>,
) -> anyhow::Result<()> {
    let placeholders = vec!["?"; columns.len()].join(",");
    let sql = format!(
        "INSERT INTO {table} ({}) VALUES ({placeholders})",
        columns.join(",")
    );
    let binds: Vec<Value> = columns
        .iter()
        .map(|col| {
            overrides
                .get(*col)
                .cloned()
                .unwrap_or_else(|| row[*col].clone())
        })
        .collect();
    exec_conn(st, conn, &sql, &binds).await?;
    Ok(())
}

const TIMING_COLUMNS: [&str; 12] = [
    "queued_at",
    "queue_wait_ms",
    "execution_elapsed_ms",
    "active_execution_ms",
    "approval_wait_ms",
    "retry_delay_ms",
    "total_elapsed_ms",
    "process_epoch",
    "monotonic_start_nanos",
    "monotonic_end_nanos",
    "timing_provenance",
    "timing_quality",
];

/// POST /api/v1/workflow-runs/import {export, conversation_id,
/// mode?: "run_record"|"template_only"} — import an exported
/// executable run as a read-only historical record (new ids,
/// remapped cross-links, no effect replayed) plus its template.
/// Idempotent per export hash + owner.
pub async fn import_run(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let export = body.get("export").cloned().unwrap_or(Value::Null);
    if export["schema"].as_str() != Some(RUN_EXPORT_SCHEMA) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "export must be a raxor.workflow-run-export/v1 document",
        ));
    }
    let mode = body["mode"].as_str().unwrap_or("run_record");
    if mode == "template_only" {
        return import_template(
            State(st),
            Some(Extension(AuthIdentity {
                key_id: owner_id,
                scopes: vec![],
            })),
            Json(json!({"export": export})),
        )
        .await;
    }
    if mode != "run_record" {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "mode must be run_record or template_only",
        ));
    }
    let conversation_id = body["conversation_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err(StatusCode::BAD_REQUEST, "conversation_id is required"))?
        .to_string();
    let conversation = fetch_one(
        &st.pool,
        "SELECT * FROM conversations WHERE id = ?",
        &[json!(conversation_id)],
    )
    .await?
    .ok_or_else(|| not_found("conversation"))?;
    if let Some(creator) = conversation["created_by_key_id"].as_str() {
        if creator != owner_id {
            return Err(not_found("conversation"));
        }
    }
    // Run-record import: pins may reference historical entries.
    let stored = crate::handler_registry::all_registered(&st, &owner_id).await?;
    let (name, definition) = parse_export_template(&export, &stored)?;
    let def = parse_template_with_handlers(&definition, &stored).map_err(typed_errors)?;
    let export_hash = sha256_hex(canonical_json(&export).as_bytes());
    // Idempotent import: same export + owner returns the same run.
    if let Some(existing) = fetch_one(
        &st.pool,
        "SELECT workflow_run_id FROM command_idempotency \
         WHERE actor_id = ? AND command_kind = 'workflow_run_import' \
           AND idempotency_key = ?",
        &[json!(owner_id), json!(export_hash)],
    )
    .await?
    {
        let run_id = existing["workflow_run_id"].as_str().unwrap_or_default();
        let run = owned_run(&st, &owner_id, run_id).await?;
        let mut snapshot = run_snapshot(&st, &run).await?;
        if let Some(obj) = snapshot.as_object_mut() {
            obj.insert("import_outcome".into(), json!("duplicate"));
        }
        return Ok(Json(snapshot).into_response());
    }
    // RSI R2 publish gate: the imported revision is inserted as
    // published (and so `/r`-runnable), so it must clear the same
    // static-analysis gate as every other publish path. Gate
    // before any row is inserted: error findings -> 422 with the
    // findings, nothing published (no template/revision/run rows).
    analysis_gate(&st, &owner_id, &def).await?;

    let source_run = &export["run"];
    let template_id = new_id();
    let revision_id = new_id();
    let run_id = new_id();
    let now = now_rfc3339();
    let source_status = source_run["status"].as_str().unwrap_or("cancelled");
    let status = match source_status {
        "completed" | "failed" | "cancelled" => source_status,
        // A non-terminal export imports as cancelled history; it
        // is never resumed or replayed.
        _ => "cancelled",
    };
    let mut conn = begin_txn(&st).await?;
    let result = async {
        exec_conn(
            &st,
            &mut conn,
            "INSERT INTO workflow_templates (id, owner_id, name, \
             description, created_at, updated_at) VALUES (?,?,?,?,?,?)",
            &[
                json!(template_id),
                json!(owner_id),
                json!(name),
                export["template"]["description"].clone(),
                json!(now.clone()),
                json!(now.clone()),
            ],
        )
        .await?;
        exec_conn(
            &st,
            &mut conn,
            "INSERT INTO workflow_template_revisions (id, \
             workflow_template_id, revision, schema_version, \
             definition_json, content_hash, status, provenance_json, \
             created_by, created_at, published_at) \
             VALUES (?,?,?,?,?,?,?,?,?,?,?)",
            &[
                json!(revision_id),
                json!(template_id),
                json!(1),
                json!(def.schema_version),
                json!(serde_json::to_string(&def).unwrap_or_default()),
                json!(template_content_hash(&def)),
                json!("published"),
                json!(json!({
                    "source": "workflow_run_export_import",
                    "export_hash": export_hash,
                    "source_run_id": export["provenance"]["source_run_id"],
                })
                .to_string()),
                json!(owner_id),
                json!(now.clone()),
                json!(now.clone()),
            ],
        )
        .await?;
        let event_sequence = source_run["events"]
            .as_array()
            .map(|events| {
                events
                    .iter()
                    .filter_map(|e| e["sequence"].as_i64())
                    .max()
                    .unwrap_or(0)
            })
            .unwrap_or(0);
        exec_conn(
            &st,
            &mut conn,
            "INSERT INTO workflow_runs (id, owner_id, conversation_id, \
             workflow_template_id, workflow_template_revision_id, \
             template_revision, template_hash, status, params_json, \
             event_sequence, failure_json, created_by, created_at, \
             started_at, completed_at, queue_wait_ms, \
             execution_elapsed_ms, approval_wait_ms, retry_delay_ms, \
             total_elapsed_ms, process_epoch, timing_provenance, \
             timing_quality) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            &[
                json!(run_id),
                json!(owner_id),
                json!(conversation_id),
                json!(template_id),
                json!(revision_id),
                json!(1),
                json!(template_content_hash(&def)),
                json!(status),
                json!(source_run["params"].to_string()),
                json!(event_sequence),
                if source_run["failure"].is_null() && status != source_status {
                    json!(json!({
                        "reason": "imported_non_terminal",
                        "source_status": source_status,
                    })
                    .to_string())
                } else if source_run["failure"].is_null() {
                    Value::Null
                } else {
                    json!(source_run["failure"].to_string())
                },
                json!(owner_id),
                json!(source_run["created_at"].as_str().unwrap_or(&now)),
                source_run["started_at"].clone(),
                source_run["completed_at"].clone(),
                source_run["timing"]["queue_wait_ms"].clone(),
                source_run["timing"]["execution_elapsed_ms"].clone(),
                source_run["timing"]["approval_wait_ms"].clone(),
                source_run["timing"]["retry_delay_ms"].clone(),
                source_run["timing"]["total_elapsed_ms"].clone(),
                source_run["timing"]["process_epoch"].clone(),
                source_run["timing"]["provenance"].clone(),
                json!("imported"),
            ],
        )
        .await?;

        // Tokens (keys preserved; ids new).
        if let Some(tokens) = source_run["tokens"].as_array() {
            for token in tokens {
                let mut overrides = Map::new();
                overrides.insert("id".into(), json!(new_id()));
                overrides.insert("workflow_run_id".into(), json!(run_id));
                insert_row_conn(
                    &st,
                    &mut conn,
                    "workflow_tokens",
                    &[
                        "id",
                        "workflow_run_id",
                        "token_key",
                        "parent_token_key",
                        "place_key",
                        "state",
                        "payload_json",
                        "provenance_json",
                        "created_at",
                        "updated_at",
                    ],
                    token,
                    &overrides,
                )
                .await?;
            }
        }
        // Executions + tasks with remapped ids.
        let mut execution_map: HashMap<String, String> = HashMap::new();
        if let Some(executions) = source_run["transition_executions"].as_array() {
            for execution in executions {
                let new_execution_id = new_id();
                if let Some(old) = execution["id"].as_str() {
                    execution_map.insert(old.to_string(), new_execution_id.clone());
                }
                let mut overrides = Map::new();
                overrides.insert("id".into(), json!(new_execution_id));
                overrides.insert("workflow_run_id".into(), json!(run_id));
                let mut columns = vec![
                    "id",
                    "workflow_run_id",
                    "transition_key",
                    "token_binding_key",
                    "attempt",
                    "status",
                    "handler_key",
                    "handler_schema_version",
                    "error_class",
                    "error_json",
                    "output_json",
                    "claim_epoch",
                    "effect_status",
                    "prompt_dispatched_at",
                    "reconciliation_json",
                    "depth",
                    "created_at",
                    "started_at",
                    "completed_at",
                ];
                columns.extend(TIMING_COLUMNS);
                insert_row_conn(
                    &st,
                    &mut conn,
                    "transition_executions",
                    &columns,
                    execution,
                    &overrides,
                )
                .await?;
            }
        }
        let mut task_map: HashMap<String, String> = HashMap::new();
        if let Some(tasks) = source_run["tasks"].as_array() {
            for task in tasks {
                if let Some(old) = task["id"].as_str() {
                    task_map.insert(old.to_string(), new_id());
                }
            }
            for task in tasks {
                let mut overrides = Map::new();
                overrides.insert(
                    "id".into(),
                    json!(task_map
                        .get(task["id"].as_str().unwrap_or(""))
                        .cloned()
                        .unwrap_or_else(new_id)),
                );
                overrides.insert("workflow_run_id".into(), json!(run_id));
                overrides.insert(
                    "transition_execution_id".into(),
                    task["transition_execution_id"]
                        .as_str()
                        .and_then(|old| execution_map.get(old))
                        .map(|id| json!(id))
                        .unwrap_or(Value::Null),
                );
                overrides.insert(
                    "parent_task_id".into(),
                    task["parent_task_id"]
                        .as_str()
                        .and_then(|old| task_map.get(old))
                        .map(|id| json!(id))
                        .unwrap_or(Value::Null),
                );
                // Provider run/session are not imported.
                overrides.insert("run_id".into(), Value::Null);
                overrides.insert("session_record_id".into(), Value::Null);
                let mut columns = vec![
                    "id",
                    "workflow_run_id",
                    "transition_execution_id",
                    "parent_task_id",
                    "kind",
                    "status",
                    "executor_key",
                    "input_json",
                    "output_json",
                    "error_json",
                    "run_id",
                    "profile_id",
                    "profile_revision",
                    "agent_id",
                    "session_record_id",
                    "context_policy_json",
                    "context_package_json",
                    "context_package_hash",
                    "created_at",
                    "started_at",
                    "completed_at",
                ];
                columns.extend(TIMING_COLUMNS);
                insert_row_conn(&st, &mut conn, "tasks", &columns, task, &overrides).await?;
            }
        }
        // Events (sequence preserved).
        if let Some(events) = source_run["events"].as_array() {
            for event in events {
                let mut overrides = Map::new();
                overrides.insert("event_id".into(), json!(new_id()));
                overrides.insert("workflow_run_id".into(), json!(run_id));
                overrides.insert("conversation_id".into(), json!(conversation_id));
                overrides.insert("actor_id".into(), Value::Null);
                overrides.insert(
                    "transition_execution_id".into(),
                    event["transition_execution_id"]
                        .as_str()
                        .and_then(|old| execution_map.get(old))
                        .map(|id| json!(id))
                        .unwrap_or(Value::Null),
                );
                overrides.insert(
                    "task_id".into(),
                    event["task_id"]
                        .as_str()
                        .and_then(|old| task_map.get(old))
                        .map(|id| json!(id))
                        .unwrap_or(Value::Null),
                );
                insert_row_conn(
                    &st,
                    &mut conn,
                    "workflow_events",
                    &[
                        "event_id",
                        "workflow_run_id",
                        "sequence",
                        "kind",
                        "schema_version",
                        "payload_json",
                        "source",
                        "actor_id",
                        "correlation_id",
                        "causation_id",
                        "conversation_id",
                        "transition_execution_id",
                        "task_id",
                        "process_epoch",
                        "monotonic_nanos",
                        "created_at",
                    ],
                    event,
                    &overrides,
                )
                .await?;
            }
        }
        // Usage records (idempotent ids derived from export hash).
        if let Some(records) = source_run["usage_records"].as_array() {
            for record in records {
                let mut imported: raxor_execution::UsageRecord =
                    serde_json::from_value(record.clone())
                        .unwrap_or_else(|_| raxor_execution::UsageRecord::new(new_id()));
                imported.usage_id = format!("import:{}:{}", &export_hash[..16], imported.usage_id);
                imported.task_id = imported
                    .task_id
                    .as_ref()
                    .and_then(|old| task_map.get(old).cloned());
                imported.run_id = None;
                imported.workflow_run_id = Some(run_id.clone());
                imported.workflow_template_id = Some(template_id.clone());
                imported.conversation_id = Some(conversation_id.clone());
                let row = serde_json::to_value(&imported).unwrap_or(json!({}));
                let mut overrides = Map::new();
                overrides.insert("id".into(), json!(imported.usage_id));
                overrides.insert("owner_id".into(), json!(owner_id));
                overrides.insert("created_at".into(), json!(now.clone()));
                insert_row_conn(
                    &st,
                    &mut conn,
                    "usage_records",
                    &[
                        "id",
                        "owner_id",
                        "task_id",
                        "run_id",
                        "workflow_run_id",
                        "workflow_template_id",
                        "conversation_id",
                        "request_order",
                        "timestamp_ms",
                        "provider_id",
                        "model",
                        "api",
                        "input_tokens",
                        "output_tokens",
                        "cached_tokens",
                        "context_used_tokens",
                        "context_size_tokens",
                        "cost_amount",
                        "cost_currency",
                        "input_budget",
                        "output_budget",
                        "semantics",
                        "accounting_source",
                        "completeness",
                        "created_at",
                    ],
                    &row,
                    &overrides,
                )
                .await?;
            }
        }
        // Admission decisions + resource samples/rollups.
        if let Some(decisions) = source_run["admission_decisions"].as_array() {
            for decision in decisions {
                let mut overrides = Map::new();
                overrides.insert("id".into(), json!(new_id()));
                overrides.insert("owner_id".into(), json!(owner_id));
                overrides.insert("workflow_run_id".into(), json!(run_id));
                overrides.insert("workflow_template_id".into(), json!(template_id));
                overrides.insert(
                    "transition_execution_id".into(),
                    decision["transition_execution_id"]
                        .as_str()
                        .and_then(|old| execution_map.get(old))
                        .map(|id| json!(id))
                        .unwrap_or(Value::Null),
                );
                overrides.insert(
                    "task_id".into(),
                    decision["task_id"]
                        .as_str()
                        .and_then(|old| task_map.get(old))
                        .map(|id| json!(id))
                        .unwrap_or(Value::Null),
                );
                insert_row_conn(
                    &st,
                    &mut conn,
                    "admission_decisions",
                    &[
                        "id",
                        "owner_id",
                        "workflow_run_id",
                        "workflow_template_id",
                        "transition_key",
                        "transition_execution_id",
                        "task_id",
                        "attempt",
                        "outcome",
                        "reasons_json",
                        "decision_json",
                        "estimator_version",
                        "estimator_sample_count",
                        "estimator_confidence",
                        "overridable",
                        "override_by",
                        "override_at",
                        "override_reason",
                        "created_at",
                    ],
                    decision,
                    &overrides,
                )
                .await?;
            }
        }
        if let Some(samples) = source_run["resource_samples"].as_array() {
            for sample in samples {
                let mut overrides = Map::new();
                overrides.insert("id".into(), json!(new_id()));
                overrides.insert("workflow_run_id".into(), json!(run_id));
                overrides.insert(
                    "task_id".into(),
                    sample["task_id"]
                        .as_str()
                        .and_then(|old| task_map.get(old))
                        .map(|id| json!(id))
                        .unwrap_or(Value::Null),
                );
                overrides.insert(
                    "transition_execution_id".into(),
                    sample["transition_execution_id"]
                        .as_str()
                        .and_then(|old| execution_map.get(old))
                        .map(|id| json!(id))
                        .unwrap_or(Value::Null),
                );
                insert_row_conn(
                    &st,
                    &mut conn,
                    "resource_samples",
                    &[
                        "id",
                        "task_id",
                        "workflow_run_id",
                        "transition_execution_id",
                        "process_scope",
                        "root_pid",
                        "sampled_at",
                        "sampled_at_ms",
                        "source",
                        "validity",
                        "partial_coverage",
                        "cpu_time_ms",
                        "cpu_percent",
                        "rss_bytes",
                        "peak_rss_bytes",
                        "system_available_memory_bytes",
                        "gpu_util_percent",
                        "vram_used_bytes",
                        "vram_available_bytes",
                        "model_load_state",
                        "created_at",
                    ],
                    sample,
                    &overrides,
                )
                .await?;
            }
        }
        exec_conn(
            &st,
            &mut conn,
            "INSERT INTO command_idempotency (actor_id, command_kind, \
             idempotency_key, request_hash, workflow_run_id, created_at) \
             VALUES (?, 'workflow_run_import', ?, ?, ?, ?)",
            &[
                json!(owner_id),
                json!(export_hash),
                json!(export_hash),
                json!(run_id),
                json!(now.clone()),
            ],
        )
        .await?;
        Ok::<(), anyhow::Error>(())
    }
    .await;
    match result {
        Ok(()) => {
            commit(&mut conn).await?;
            let run = owned_run(&st, &owner_id, &run_id).await?;
            let mut snapshot = run_snapshot(&st, &run).await?;
            if let Some(obj) = snapshot.as_object_mut() {
                obj.insert("import_outcome".into(), json!("imported"));
                obj.insert("imported_template_id".into(), json!(template_id));
            }
            Ok((StatusCode::CREATED, Json(snapshot)).into_response())
        }
        Err(e) => {
            rollback(&mut conn).await;
            Err(e.into())
        }
    }
}

#[cfg(test)]
mod export_redaction_tests {
    use super::redact_export;
    use serde_json::json;

    #[test]
    fn compound_keys_redacted_metrics_and_refs_kept() {
        let v = redact_export(&json!({
            "x-api-key": "v1", "authToken": "v2", "private-key": "v3",
            "client_secret": "v4", "set-cookie": "v5",
            "input_tokens": 42, "token_key": "k", "tokenCount": 7,
            "public_key": "pub", "secret_ref": "vault://x",
        }));
        let text = v.to_string();
        for leaked in ["\"v1\"", "\"v2\"", "\"v3\"", "\"v4\"", "\"v5\""] {
            assert!(!text.contains(leaked), "{text}");
        }
        assert_eq!(v["input_tokens"], json!(42));
        assert_eq!(v["token_key"], json!("k"));
        assert_eq!(v["public_key"], json!("pub"));
        assert_eq!(v["secret_ref"], json!("vault://x"));
    }

    #[test]
    fn embedded_text_credentials_redacted() {
        let body = [
            "Authorization: Bearer abcdef0123456789",
            "APCA_API_SECRET_KEY=supersecretvalue",
            "fetch https://user:hunter2@example.com/x",
            "-----BEGIN PRIVATE KEY-----\nMIIB\n-----END PRIVATE KEY-----",
            "ordinary readme body stays",
        ]
        .join("\n");
        let v = redact_export(&json!({"result": body}));
        let text = v.to_string();
        for leaked in ["abcdef0123456789", "supersecretvalue", "hunter2", "MIIB"] {
            assert!(!text.contains(leaked), "{text}");
        }
        assert!(text.contains("ordinary readme body stays"), "{text}");
    }
}
