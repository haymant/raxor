//! Executable deterministic workflows (WORKFLOW-ADR Slice 1).
//!
//! Flag-gated (`RAXOR_WORKFLOWS=1`): with the flag off every handler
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

fn process_epoch() -> &'static str {
    static EPOCH: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    EPOCH.get_or_init(new_id)
}
fn monotonic_nanos() -> String {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START
        .get_or_init(Instant::now)
        .elapsed()
        .as_nanos()
        .to_string()
}

fn gate(st: &AppState) -> Result<(), ApiError> {
    if st.cfg.workflows_enabled {
        Ok(())
    } else {
        Err(not_found("workflow"))
    }
}

fn owner(identity: &Option<Extension<AuthIdentity>>) -> Result<String, ApiError> {
    identity
        .as_ref()
        .map(|Extension(id)| id.key_id.clone())
        .filter(|k| !k.is_empty())
        .ok_or_else(|| err(StatusCode::UNAUTHORIZED, "authenticated identity required"))
}

fn typed_errors(errors: Vec<TemplateError>) -> ApiError {
    // ApiError carries a message string; embed the typed details as
    // JSON after a stable prefix the UI/tests can parse.
    let details = serde_json::to_string(&errors).unwrap_or_default();
    err(
        StatusCode::BAD_REQUEST,
        format!("validation failed: {details}"),
    )
}

// ---------- transaction helpers ----------

async fn begin_txn(st: &AppState) -> anyhow::Result<AnyConnection> {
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

async fn commit(conn: &mut AnyConnection) -> anyhow::Result<()> {
    sqlx::query("COMMIT").execute(&mut **conn).await?;
    Ok(())
}
async fn rollback(conn: &mut AnyConnection) {
    let _ = sqlx::query("ROLLBACK").execute(&mut **conn).await;
}

async fn exec_conn(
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

async fn fetch_conn(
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

async fn fetch_one_conn(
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
async fn append_event(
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

// ---------- templates ----------

async fn owned_template(st: &AppState, owner_id: &str, id: &str) -> Result<Value, ApiError> {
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

fn parse_definition(body: &Value) -> Result<TemplateDefinition, ApiError> {
    let definition = body
        .get("definition")
        .ok_or_else(|| err(StatusCode::BAD_REQUEST, "definition is required"))?;
    parse_template(definition).map_err(typed_errors)
}

async fn insert_revision(
    st: &AppState,
    template_id: &str,
    owner_id: &str,
    def: &TemplateDefinition,
    publish: bool,
    provenance: &Value,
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
             provenance_json, created_by, created_at, published_at) \
             VALUES (?,?,?,?,?,?,?,?,?,?,?)",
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

pub async fn list_handlers(State(st): State<AppState>) -> ApiResult {
    gate(&st)?;
    Ok(Json(json!({ "items": handler_registry() })).into_response())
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
    let def = parse_definition(&body)?;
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
    let publish = body["publish"].as_bool().unwrap_or(false);
    let provenance = body
        .get("provenance")
        .cloned()
        .unwrap_or_else(|| json!({"source": "json_import"}));
    let revision = insert_revision(&st, &id, &owner_id, &def, publish, &provenance).await?;
    let template = owned_template(&st, &owner_id, &id).await?;
    let mut view = template_view(&st, template).await?;
    if let Some(obj) = view.as_object_mut() {
        obj.insert("revision".into(), revision);
    }
    Ok((StatusCode::CREATED, Json(view)).into_response())
}

pub async fn list_templates(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let rows = fetch_all(
        &st.pool,
        "SELECT * FROM workflow_templates WHERE owner_id = ? \
         AND archived_at IS NULL ORDER BY updated_at DESC LIMIT 500",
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
    owned_template(&st, &owner_id, &id).await?;
    let def = parse_definition(&body)?;
    let publish = body["publish"].as_bool().unwrap_or(false);
    let provenance = body
        .get("provenance")
        .cloned()
        .unwrap_or_else(|| json!({"source": "json_import"}));
    let revision = insert_revision(&st, &id, &owner_id, &def, publish, &provenance).await?;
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
    owned_template(&st, &owner_id, &id).await?;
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
    // Re-validate the exact stored definition before publishing.
    let def = parse_template(&revision["definition_json"]).map_err(typed_errors)?;
    if template_content_hash(&def) != revision["content_hash"].as_str().unwrap_or("") {
        return Err(err(
            StatusCode::CONFLICT,
            "stored definition does not match its content hash",
        ));
    }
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

fn run_response(run: &Value) -> Value {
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
        "template_hash": run["template_hash"],
        "status": run["status"],
        "params": run["params_json"],
        "workspace_id": run["workspace_id"],
        "worktree_id": run["worktree_id"],
        "event_cursor": run["event_sequence"],
        "failure": run["failure_json"],
        "created_at": run["created_at"],
        "started_at": run["started_at"],
        "completed_at": run["completed_at"],
    })
}

async fn owned_run(st: &AppState, owner_id: &str, id: &str) -> Result<Value, ApiError> {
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
    let workspace_id = obj
        .get("workspace_id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let worktree_id = obj
        .get("worktree_id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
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
        return Ok((StatusCode::OK, Json(run_response(&run))).into_response());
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
    if let Some(ws) = &workspace_id {
        fetch_one(
            &st.pool,
            "SELECT id FROM workspaces WHERE id = ?",
            &[json!(ws)],
        )
        .await?
        .ok_or_else(|| not_found("workspace"))?;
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
    let def = parse_template(&revision["definition_json"]).map_err(typed_errors)?;
    let normalized_params = validate_params(&def, &params).map_err(typed_errors)?;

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
             workspace_id, worktree_id, event_sequence, created_by, created_at) \
             VALUES (?,?,?,?,?,?,?,'queued',?,?,?,0,?,?)",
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
                    json!(json!({"event_sequence": sequence}).to_string()),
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
            let run = owned_run(&st, &owner_id, &run_id).await?;
            spawn_workflow_worker(st.clone(), run_id);
            Ok((StatusCode::CREATED, Json(run_response(&run))).into_response())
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
            Ok((StatusCode::OK, Json(run_response(&run))).into_response())
        }
        Err(e) => {
            rollback(&mut conn).await;
            Err(e.into())
        }
    }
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

async fn run_snapshot(st: &AppState, run: &Value) -> Result<Value, ApiError> {
    let run_id = run["id"].clone();
    let revision = fetch_one(
        &st.pool,
        "SELECT * FROM workflow_template_revisions WHERE id = ?",
        &[run["workflow_template_revision_id"].clone()],
    )
    .await?;
    let tokens = fetch_all(
        &st.pool,
        "SELECT * FROM workflow_tokens WHERE workflow_run_id = ? \
         ORDER BY created_at, token_key",
        std::slice::from_ref(&run_id),
    )
    .await?;
    let executions = fetch_all(
        &st.pool,
        "SELECT * FROM transition_executions WHERE workflow_run_id = ? \
         ORDER BY created_at, transition_key, attempt",
        std::slice::from_ref(&run_id),
    )
    .await?;
    let tasks = fetch_all(
        &st.pool,
        "SELECT * FROM tasks WHERE workflow_run_id = ? ORDER BY created_at",
        std::slice::from_ref(&run_id),
    )
    .await?;
    let mut out = run_response(run);
    if let Some(obj) = out.as_object_mut() {
        obj.insert(
            "definition".into(),
            revision
                .as_ref()
                .map(|r| r["definition_json"].clone())
                .unwrap_or(Value::Null),
        );
        obj.insert("tokens".into(), json!(tokens));
        obj.insert("transition_executions".into(), json!(executions));
        obj.insert("tasks".into(), json!(tasks));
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
            return Ok::<Value, anyhow::Error>(fresh);
        }
        exec_conn(
            &st,
            &mut conn,
            "UPDATE workflow_runs SET status = 'cancel_requested', \
             cancel_requested_at = ? WHERE id = ?",
            &[json!(now_rfc3339()), json!(id)],
        )
        .await?;
        append_event(
            &st,
            &mut conn,
            &fresh,
            "WorkflowRunCancelRequested",
            json!({"status": "cancel_requested"}),
            Some(&owner_id),
            None,
            None,
        )
        .await?;
        fetch_one_conn(
            &st,
            &mut conn,
            "SELECT * FROM workflow_runs WHERE id = ?",
            &[json!(id)],
        )
        .await?
        .ok_or_else(|| anyhow::anyhow!("run vanished"))
    }
    .await;
    match result {
        Ok(row) => {
            commit(&mut conn).await?;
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

struct Claim {
    execution_id: String,
    task_id: String,
    transition: TemplateTransition,
    consumed: Vec<Value>,         // token rows consumed on success
    failed_inputs: Vec<Value>,    // failed token rows absorbed by join
    inputs: Vec<(String, Value)>, // handler inputs
    read_inputs: Vec<(String, Value)>,
    attempt: i64,
}

enum Step {
    Claimed(Box<Claim>),
    Continue,
    Wait(u64),
    Terminal,
}

pub fn spawn_workflow_worker(st: AppState, run_id: String) {
    if !st.cfg.workflows_enabled {
        return;
    }
    {
        let mut guard = st.workflow_workers.lock().unwrap();
        if !guard.insert(run_id.clone()) {
            return;
        }
    }
    tokio::spawn(async move {
        let _ = drive_workflow_run(&st, &run_id).await;
        st.workflow_workers.lock().unwrap().remove(&run_id);
    });
}

/// Resume non-terminal runs after restart (serve path).
pub async fn resume_workflow_runs(st: &AppState) {
    if !st.cfg.workflows_enabled {
        return;
    }
    if let Ok(rows) = fetch_all(
        &st.pool,
        "SELECT id FROM workflow_runs WHERE status IN \
         ('queued', 'running', 'cancel_requested') LIMIT 500",
        &[],
    )
    .await
    {
        for row in rows {
            if let Some(id) = row["id"].as_str() {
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
    for _ in 0..10_000 {
        match claim_next(st, run_id).await? {
            Step::Terminal => return Ok(()),
            Step::Continue => continue,
            Step::Wait(ms) => {
                tokio::time::sleep(Duration::from_millis(ms.min(1000))).await;
            }
            Step::Claimed(claim) => {
                if let Some(delay) = claim.transition.delay_ms {
                    // Bounded deterministic delay; poll for cancel.
                    let mut waited = 0u64;
                    while waited < delay {
                        let slice = (delay - waited).min(25);
                        tokio::time::sleep(Duration::from_millis(slice)).await;
                        waited += slice;
                        if is_cancel_requested(st, run_id).await {
                            break;
                        }
                    }
                }
                if is_cancel_requested(st, run_id).await {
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
                let outcome = execute_handler(st, run_id, &claim, &ctx).await;
                match outcome {
                    Ok(output) => complete_claim(st, run_id, &claim, output).await?,
                    Err(failure) => {
                        if let Some(backoff) = fail_claim(st, run_id, &claim, &failure).await? {
                            if backoff > 0 {
                                tokio::time::sleep(Duration::from_millis(backoff)).await;
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

async fn is_cancel_requested(st: &AppState, run_id: &str) -> bool {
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

async fn execute_handler(
    st: &AppState,
    run_id: &str,
    claim: &Claim,
    ctx: &EvalContext<'_>,
) -> Result<Value, HandlerFailure> {
    let transition = &claim.transition;
    let output = if transition.handler_key == "builtin.copy_artifact" {
        copy_artifact(st, run_id, claim).await?
    } else {
        execute_builtin(
            &transition.handler_key,
            &transition.args,
            &claim.inputs,
            ctx,
        )?
    };
    apply_mappings(&transition.output_mappings, ctx, output)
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
    if status == "cancel_requested" {
        finalize_cancel_txn(st, conn, &run).await?;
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
    let def: TemplateDefinition = serde_json::from_value(revision["definition_json"].clone())?;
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

    // Another worker holds a claim: observe, don't double-fire.
    if executions.iter().any(|e| e["status"] == "claimed") {
        return Ok(Step::Wait(50));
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
                         started_at = COALESCE(started_at, ?) WHERE id = ?",
                        &[json!(now_rfc3339()), json!(run_id)],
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
                exec_conn(
                    st,
                    conn,
                    "INSERT INTO transition_executions (id, workflow_run_id, \
                     transition_key, token_binding_key, attempt, status, \
                     handler_key, handler_schema_version, output_json, \
                     created_at, started_at) \
                     VALUES (?,?,?,?,?,'claimed',?,?,?,?,?)",
                    &[
                        json!(execution_id),
                        json!(run_id),
                        json!(transition.key),
                        json!(binding),
                        json!(attempt),
                        json!(transition.handler_key),
                        json!(transition.handler_schema_version),
                        json!(json!({"_cancelled_places": cancelled_places}).to_string()),
                        json!(now.clone()),
                        json!(now.clone()),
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
                exec_conn(
                    st,
                    conn,
                    "INSERT INTO tasks (id, workflow_run_id, \
                     transition_execution_id, kind, status, executor_key, \
                     input_json, created_at, started_at) \
                     VALUES (?,?,?,'deterministic_handler','running',?,?,?,?)",
                    &[
                        json!(task_id),
                        json!(run_id),
                        json!(execution_id),
                        json!(transition.handler_key),
                        json!(json!({
                            "transition_key": transition.key,
                            "inputs": handler_inputs.iter()
                                .map(|(p, v)| json!({"place": p, "payload": v}))
                                .collect::<Vec<_>>(),
                        })
                        .to_string()),
                        json!(now.clone()),
                        json!(now),
                    ],
                )
                .await?;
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
    fail_run_txn(st, conn, &run, reason, json!({"reason": reason})).await?;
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
            json!(json!({"event_sequence": event_sequence}).to_string()),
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
        let revision = fetch_one_conn(
            st,
            &mut conn,
            "SELECT * FROM workflow_template_revisions WHERE id = ?",
            &[run["workflow_template_revision_id"].clone()],
        )
        .await?
        .ok_or_else(|| anyhow::anyhow!("revision vanished"))?;
        let def: TemplateDefinition = serde_json::from_value(revision["definition_json"].clone())?;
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
        exec_conn(
            st,
            &mut conn,
            "UPDATE transition_executions SET status = 'completed', \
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
        Ok(()) => commit(&mut conn).await,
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
        let revision = fetch_one_conn(
            st,
            &mut conn,
            "SELECT * FROM workflow_template_revisions WHERE id = ?",
            &[run["workflow_template_revision_id"].clone()],
        )
        .await?
        .ok_or_else(|| anyhow::anyhow!("revision vanished"))?;
        let def: TemplateDefinition = serde_json::from_value(revision["definition_json"].clone())?;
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
        let retryable = failure.retryable
            && lookup_handler(
                &claim.transition.handler_key,
                claim.transition.handler_schema_version,
            )
            .map(|spec| spec.retryable_error_classes.contains(&failure.error_class))
            .unwrap_or(false);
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
         completed_at = ? WHERE workflow_run_id = ? AND status = 'claimed'",
        &[json!(now.clone()), run["id"].clone()],
    )
    .await?;
    exec_conn(
        st,
        conn,
        "UPDATE tasks SET status = 'cancelled', completed_at = ? \
         WHERE workflow_run_id = ? AND status IN ('queued', 'running')",
        &[json!(now.clone()), run["id"].clone()],
    )
    .await?;
    exec_conn(
        st,
        conn,
        "UPDATE workflow_runs SET status = 'cancelled', completed_at = ? \
         WHERE id = ?",
        &[json!(now), run["id"].clone()],
    )
    .await?;
    append_event(
        st,
        conn,
        run,
        "WorkflowRunCancelled",
        json!({"status": "cancelled"}),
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
