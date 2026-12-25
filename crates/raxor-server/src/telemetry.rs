//! Measurement persistence + APIs (WORKFLOW-ADR Waves R3–R5):
//! usage accounting, task timing, resource samples, admission
//! decisions. Pure aggregation/decision logic lives in
//! `raxor-execution` (`usage` / `timing` / `resource` /
//! `admission` / `local_model`); this module owns SQL, OS sampling,
//! and HTTP shapes. Unknown measurements stay `None`/NULL — never
//! zero (§11, §15.18).

use crate::auth::AuthIdentity;
use crate::db::{execute, fetch_all, fetch_one, Db};
use crate::routes::{err, not_found, ApiError, ApiResult};
use crate::AppState;
use axum::{
    extract::{Extension, Query, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use raxor_core::now_rfc3339;
use raxor_execution::usage::{normalize, page, reconcile, UsageCursor};
use raxor_execution::{
    AccountingSource, RecordOutcome, UsageCompleteness, UsageRecord, UsageSemantics,
};
use serde_json::{json, Value};
use std::collections::HashMap;

pub fn owner_of(identity: &Option<Extension<AuthIdentity>>) -> Result<String, ApiError> {
    identity
        .as_ref()
        .map(|Extension(id)| id.key_id.clone())
        .filter(|k| !k.is_empty())
        .ok_or_else(|| err(StatusCode::UNAUTHORIZED, "authenticated identity required"))
}

fn source_str(s: AccountingSource) -> &'static str {
    match s {
        AccountingSource::ProviderReported => "provider_reported",
        AccountingSource::TokenizerCounted => "tokenizer_counted",
        AccountingSource::Estimated => "estimated",
    }
}
fn completeness_str(c: UsageCompleteness) -> &'static str {
    match c {
        UsageCompleteness::Complete => "complete",
        UsageCompleteness::Partial => "partial",
        UsageCompleteness::Unknown => "unknown",
    }
}
fn semantics_str(s: UsageSemantics) -> &'static str {
    match s {
        UsageSemantics::Delta => "delta",
        UsageSemantics::Snapshot => "snapshot",
    }
}

fn opt_i64(v: Option<u64>) -> Value {
    v.map(|n| json!(n as i64)).unwrap_or(Value::Null)
}
fn opt_str(v: &Option<String>) -> Value {
    v.clone().map(|s| json!(s)).unwrap_or(Value::Null)
}

/// Persist one usage record idempotently (`usage_id` PK).
/// Completeness is re-derived here, never trusted from the caller.
pub async fn record_usage(
    pool: &Db,
    owner_id: Option<&str>,
    record: UsageRecord,
) -> anyhow::Result<RecordOutcome> {
    let record = normalize(record);
    let rows = execute(
        pool,
        "INSERT INTO usage_records (id, owner_id, task_id, run_id, \
         workflow_run_id, workflow_template_id, conversation_id, \
         request_order, timestamp_ms, provider_id, model, api, \
         input_tokens, output_tokens, cached_tokens, \
         context_used_tokens, context_size_tokens, cost_amount, \
         cost_currency, input_budget, output_budget, semantics, \
         accounting_source, completeness, created_at) \
         VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) \
         ON CONFLICT(id) DO NOTHING",
        &[
            json!(record.usage_id),
            opt_str(&owner_id.map(str::to_string)),
            opt_str(&record.task_id),
            opt_str(&record.run_id),
            opt_str(&record.workflow_run_id),
            opt_str(&record.workflow_template_id),
            opt_str(&record.conversation_id),
            json!(record.request_order as i64),
            json!(record.timestamp_ms as i64),
            opt_str(&record.provider_id),
            opt_str(&record.model),
            opt_str(&record.api),
            opt_i64(record.input_tokens),
            opt_i64(record.output_tokens),
            opt_i64(record.cached_tokens),
            opt_i64(record.context_used_tokens),
            opt_i64(record.context_size_tokens),
            record.cost_amount.map(|c| json!(c)).unwrap_or(Value::Null),
            opt_str(&record.cost_currency),
            opt_i64(record.input_budget.map(u64::from)),
            opt_i64(record.output_budget.map(u64::from)),
            json!(semantics_str(record.semantics)),
            json!(source_str(record.accounting_source)),
            json!(completeness_str(record.completeness)),
            json!(now_rfc3339()),
        ],
    )
    .await?;
    Ok(if rows > 0 {
        RecordOutcome::Recorded
    } else {
        RecordOutcome::Duplicate
    })
}

pub fn row_to_usage_record(row: &Value) -> UsageRecord {
    let s = |k: &str| row[k].as_str().map(str::to_string);
    let u = |k: &str| row[k].as_i64().filter(|n| *n >= 0).map(|n| n as u64);
    UsageRecord {
        usage_id: s("id").unwrap_or_default(),
        task_id: s("task_id"),
        run_id: s("run_id"),
        workflow_run_id: s("workflow_run_id"),
        workflow_template_id: s("workflow_template_id"),
        conversation_id: s("conversation_id"),
        request_order: u("request_order").unwrap_or(0),
        timestamp_ms: u("timestamp_ms").unwrap_or(0),
        provider_id: s("provider_id"),
        model: s("model"),
        api: s("api"),
        input_tokens: u("input_tokens"),
        output_tokens: u("output_tokens"),
        cached_tokens: u("cached_tokens"),
        context_used_tokens: u("context_used_tokens"),
        context_size_tokens: u("context_size_tokens"),
        cost_amount: row["cost_amount"].as_f64(),
        cost_currency: s("cost_currency"),
        input_budget: u("input_budget").map(|n| n as u32),
        output_budget: u("output_budget").map(|n| n as u32),
        semantics: if row["semantics"] == "snapshot" {
            UsageSemantics::Snapshot
        } else {
            UsageSemantics::Delta
        },
        accounting_source: match row["accounting_source"].as_str() {
            Some("provider_reported") => AccountingSource::ProviderReported,
            Some("tokenizer_counted") => AccountingSource::TokenizerCounted,
            _ => AccountingSource::Estimated,
        },
        completeness: match row["completeness"].as_str() {
            Some("complete") => UsageCompleteness::Complete,
            Some("partial") => UsageCompleteness::Partial,
            _ => UsageCompleteness::Unknown,
        },
    }
}

const USAGE_FILTERS: [&str; 6] = [
    "task_id",
    "run_id",
    "workflow_run_id",
    "workflow_template_id",
    "conversation_id",
    "provider_id",
];

/// Fetch usage records for an owner with optional dimension
/// filters. Capped; `truncated` says whether the cap was hit so
/// aggregates are never silently partial.
pub async fn fetch_usage(
    pool: &Db,
    owner_id: &str,
    filters: &HashMap<String, String>,
) -> anyhow::Result<(Vec<UsageRecord>, bool)> {
    let mut sql =
        "SELECT * FROM usage_records WHERE (owner_id = ? OR owner_id IS NULL OR owner_id = 'local')".to_string();
    let mut binds = vec![json!(owner_id)];
    for key in USAGE_FILTERS {
        if let Some(value) = filters.get(key) {
            sql.push_str(&format!(" AND {key} = ?"));
            binds.push(json!(value));
        }
    }
    sql.push_str(" ORDER BY timestamp_ms, request_order, id LIMIT 10001");
    let rows = fetch_all(pool, &sql, &binds).await?;
    let truncated = rows.len() > 10_000;
    Ok((
        rows.iter().take(10_000).map(row_to_usage_record).collect(),
        truncated,
    ))
}

/// Usage summary embedded in a workflow-run snapshot: stats +
/// per-task reconciliation for that run.
pub fn usage_summary_json(records: &[UsageRecord]) -> Value {
    let rec = reconcile(records);
    json!({
        "stats": rec.total,
        "by_task": rec.by_task,
        "reconciles": rec.reconciles,
        "discrepancies": rec.discrepancies,
    })
}

/// POST /api/v1/usage-records — adapter-facing record endpoint.
/// Body is a `UsageRecord`; `usage_id` is the idempotency key, so a
/// replayed record returns `duplicate` and changes nothing.
/// Dimension ids, when present, must belong to the caller.
pub async fn post_usage_record(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(body): Json<Value>,
) -> ApiResult {
    let owner_id = owner_of(&identity)?;
    let record: UsageRecord = serde_json::from_value(body).map_err(|e| {
        err(
            StatusCode::BAD_REQUEST,
            format!("invalid usage record: {e}"),
        )
    })?;
    if record.usage_id.is_empty() || record.usage_id.len() > 256 {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "usage_id is required (max 256 chars)",
        ));
    }
    // Ownership checks for the dimensions that have owners.
    if let Some(wfr) = &record.workflow_run_id {
        fetch_one(
            &st.pool,
            "SELECT id FROM workflow_runs WHERE id = ? AND owner_id = ?",
            &[json!(wfr), json!(owner_id)],
        )
        .await?
        .ok_or_else(|| not_found("workflow run"))?;
    }
    if let Some(tpl) = &record.workflow_template_id {
        fetch_one(
            &st.pool,
            "SELECT id FROM workflow_templates WHERE id = ? AND owner_id = ?",
            &[json!(tpl), json!(owner_id)],
        )
        .await?
        .ok_or_else(|| not_found("workflow template"))?;
    }
    if let Some(conv) = &record.conversation_id {
        let row = fetch_one(
            &st.pool,
            "SELECT created_by_key_id, owner_id FROM conversations WHERE id = ?",
            &[json!(conv)],
        )
        .await?
        .ok_or_else(|| not_found("conversation"))?;
        let creator = row["created_by_key_id"]
            .as_str()
            .or_else(|| row["owner_id"].as_str());
        if let Some(creator) = creator {
            if creator != owner_id && creator != "local" {
                return Err(not_found("conversation"));
            }
        }
    }
    let outcome = record_usage(&st.pool, Some(&owner_id), record.clone()).await?;
    let stored = normalize(record);
    Ok(Json(json!({
        "outcome": outcome,
        "record": stored,
    }))
    .into_response())
}

/// GET /api/v1/usage-records?task_id=&run_id=&workflow_run_id=
///   &workflow_template_id=&conversation_id=&provider_id=
///   &limit=&cursor_timestamp_ms=&cursor_id=
/// Returns a stable cursor page plus stats and the full
/// reconciliation over the filtered set.
pub async fn list_usage_records(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    let owner_id = owner_of(&identity)?;
    let (records, truncated) = fetch_usage(&st.pool, &owner_id, &q).await?;
    let cursor = match (q.get("cursor_timestamp_ms"), q.get("cursor_id")) {
        (Some(ts), Some(id)) => Some(UsageCursor {
            timestamp_ms: ts.parse().unwrap_or(0),
            id: id.clone(),
        }),
        _ => None,
    };
    let limit = q.get("limit").and_then(|v| v.parse::<usize>().ok());
    let page = page(&records, limit, cursor.as_ref());
    let rec = reconcile(&records);
    Ok(Json(json!({
        "items": page.records,
        "next_cursor": page.next_cursor,
        "has_more": page.has_more,
        "limit": page.limit,
        "truncated": truncated,
        "stats": rec.total,
        "reconciliation": rec,
    }))
    .into_response())
}
