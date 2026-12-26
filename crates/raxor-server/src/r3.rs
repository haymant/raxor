//! RSI R3 (docs/RSI-VISION.md R3, docs/WORKFLOW-R3.md):
//! enhancement proposals (convert against an existing workflow ->
//! diff -> revision proposal, equivalence + held-out evidence
//! required at publish), recurring tool/handler pattern mining
//! (opt-in proposals, never auto-published), outcome feedback
//! (failed/cancelled/edited runs -> repair signals), and
//! script-handler adaptation (heredoc/inline script -> adapted
//! stdin/JSON contract draft in the local handler repo, tested,
//! commit/pin only on explicit user action, never pushed).
use crate::auth::AuthIdentity;
use crate::db::{fetch_all, fetch_one};
use crate::routes::{err, not_found, ApiError, ApiResult};
use crate::workflows::{
    compile_proposal, gate, insert_proposal, latest_published_revision, owned_proposal,
    owned_template, owner, proposal_view, resolve_source_scope, ProposalDraft, ProposalMeta,
};
use crate::AppState;
use axum::{
    extract::{Extension, Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use raxor_core::{new_id, now_rfc3339};
use raxor_workflow::conversion::{CompiledProposal, TransitionClassification};
use raxor_workflow::r3::{
    adapt_script, definition_diff, handler_name_slug, mine_patterns, pattern_definition,
    SequenceSource, SequenceStep,
};
use raxor_workflow::template::{canonical_json, sha256_hex, EffectClass};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;

// ---------- (a) enhancement ----------

/// POST /api/v1/workflow-templates/{id}/enhance
/// {conversation_id, scope, name?, profile_id?, llm_draft?} —
/// convert a conversation scope against an existing template:
/// the proposal is bound to the target template + its latest
/// published revision and carries the structural diff. It
/// publishes only as a revision of the target and only with
/// equivalence evidence incl. held-out variants (see
/// workflows::enhancement_evidence); it never creates a new
/// template.
pub async fn enhance_template(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let template = owned_template(&st, &owner_id, &id).await?;
    if template["owner_id"].as_str() != Some(owner_id.as_str()) {
        return Err(err(
            StatusCode::FORBIDDEN,
            "system templates cannot be enhanced; copy it to an owner template first",
        ));
    }
    if !template["archived_at"].is_null() {
        return Err(err(StatusCode::CONFLICT, "template is archived"));
    }
    let target_revision = latest_published_revision(&st, &id).await?.ok_or_else(|| {
        err(
            StatusCode::CONFLICT,
            "template has no published revision to enhance against",
        )
    })?;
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
        .unwrap_or_else(|| template["name"].as_str().unwrap_or("Workflow").to_string());
    let draft = compile_proposal(&st, &owner_id, &source, &body).await?;
    let diff = draft.compiled.as_ref().map(|c| {
        definition_diff(
            &target_revision["definition_json"],
            &serde_json::to_value(&c.definition).unwrap_or_default(),
        )
    });
    let meta = ProposalMeta {
        kind: "enhancement",
        target_template_id: Some(id.clone()),
        target_revision_id: target_revision["id"].as_str().map(str::to_string),
        diff,
        pattern_candidate_id: None,
    };
    let row = insert_proposal(&st, &owner_id, &name, &source, &draft, &meta).await?;
    let mut view = proposal_view(&row);
    view["outcome_signals"] = json!(open_signals_for(&st, &owner_id, &row).await);
    view["publish_gate"] = json!({
        "requires_equivalence_evidence": true,
        "requires_held_out_variants": true,
        "publishes_as": "revision_of_target_template",
        "next_action": "POST /workflow-proposals/{id}/autonomous-convert \
            with held_out_variants (params + expected output); publish \
            happens on its pass, or manually after a verified pass",
    });
    Ok((StatusCode::CREATED, Json(view)).into_response())
}

// ---------- (c) outcome feedback ----------

fn fingerprint(parts: &[&str]) -> String {
    sha256_hex(parts.join("\u{1f}").as_bytes())
}

async fn upsert_signal(st: &AppState, owner_id: &str, signal: &Value) -> Result<bool, ApiError> {
    let fp = signal["fingerprint"].as_str().unwrap_or_default();
    let existing = fetch_one(
        &st.pool,
        "SELECT id, status, occurrences FROM workflow_outcome_signals \
         WHERE owner_id = ? AND fingerprint = ?",
        &[json!(owner_id), json!(fp)],
    )
    .await?;
    let now = now_rfc3339();
    match existing {
        None => {
            crate::db::execute(
                &st.pool,
                "INSERT INTO workflow_outcome_signals (id, owner_id, \
                 fingerprint, kind, workflow_template_id, \
                 workflow_template_revision_id, workflow_run_id, \
                 proposal_id, conversation_id, transition_key, \
                 handler_key, summary, detail_json, occurrences, \
                 status, created_at, updated_at) \
                 VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,'open',?,?)",
                &[
                    json!(new_id()),
                    json!(owner_id),
                    json!(fp),
                    signal["kind"].clone(),
                    signal["workflow_template_id"].clone(),
                    signal["workflow_template_revision_id"].clone(),
                    signal["workflow_run_id"].clone(),
                    signal["proposal_id"].clone(),
                    signal["conversation_id"].clone(),
                    signal["transition_key"].clone(),
                    signal["handler_key"].clone(),
                    signal["summary"].clone(),
                    json!(signal["detail"].to_string()),
                    signal["occurrences"].clone(),
                    json!(now.clone()),
                    json!(now),
                ],
            )
            .await?;
            Ok(true)
        }
        Some(row) => {
            // Re-collection is idempotent: occurrences is the
            // recomputed total. A resolved signal reopens only
            // when the outcome recurs beyond the resolved count.
            let occurrences = signal["occurrences"].as_i64().unwrap_or(1);
            let reopen = row["status"] == "resolved"
                && occurrences > row["occurrences"].as_i64().unwrap_or(0);
            crate::db::execute(
                &st.pool,
                "UPDATE workflow_outcome_signals SET summary = ?, \
                 detail_json = ?, occurrences = ?, \
                 status = CASE WHEN ? THEN 'open' ELSE status END, \
                 updated_at = ? WHERE id = ?",
                &[
                    signal["summary"].clone(),
                    json!(signal["detail"].to_string()),
                    json!(occurrences),
                    json!(if reopen { 1 } else { 0 }),
                    json!(now),
                    row["id"].clone(),
                ],
            )
            .await?;
            Ok(false)
        }
    }
}

/// Collect outcome signals from failed/cancelled runs, failed
/// transitions, workflows edited after being run, revised
/// proposals, and failed autonomous conversions. Idempotent
/// (fingerprinted upserts with recomputed occurrence counts).
pub async fn collect_outcome_signals(st: &AppState, owner_id: &str) -> Result<Value, ApiError> {
    let mut signals: Vec<Value> = Vec::new();
    // Failed / cancelled live runs, aggregated per template+status.
    let runs = fetch_all(
        &st.pool,
        "SELECT id, workflow_template_id, workflow_template_revision_id, \
         conversation_id, status, failure_json, created_at \
         FROM workflow_runs WHERE owner_id = ? AND mode = 'live' \
         AND status IN ('failed', 'cancelled') \
         ORDER BY created_at DESC LIMIT 1000",
        &[json!(owner_id)],
    )
    .await?;
    let mut by_run: HashMap<String, Value> = HashMap::new();
    for run in &runs {
        let kind = if run["status"] == "cancelled" {
            "run_cancelled"
        } else {
            "run_failed"
        };
        let template = run["workflow_template_id"].as_str().unwrap_or_default();
        let key = fingerprint(&[kind, template]);
        let entry = by_run.entry(key.clone()).or_insert_with(|| {
            json!({
                "fingerprint": key, "kind": kind,
                "workflow_template_id": run["workflow_template_id"],
                "workflow_template_revision_id": run["workflow_template_revision_id"],
                "workflow_run_id": run["id"],
                "proposal_id": Value::Null,
                "conversation_id": run["conversation_id"],
                "transition_key": Value::Null, "handler_key": Value::Null,
                "occurrences": 0,
                "detail": {"example_run_ids": [], "latest_failure": run["failure_json"]},
            })
        });
        entry["occurrences"] = json!(entry["occurrences"].as_i64().unwrap_or(0) + 1);
        if let Some(ids) = entry["detail"]["example_run_ids"].as_array_mut() {
            if ids.len() < 5 {
                ids.push(run["id"].clone());
            }
        }
    }
    for (_, mut signal) in by_run {
        let n = signal["occurrences"].as_i64().unwrap_or(0);
        signal["summary"] = json!(format!(
            "{} {} run(s) of this workflow; latest failure: {}",
            n,
            if signal["kind"] == "run_cancelled" {
                "cancelled"
            } else {
                "failed"
            },
            signal["detail"]["latest_failure"]["message"]
                .as_str()
                .unwrap_or("(no failure message recorded)")
        ));
        signals.push(signal);
    }
    // Failed transitions, aggregated per template+transition+error.
    let transitions = fetch_all(
        &st.pool,
        "SELECT te.transition_key, te.handler_key, te.error_class, \
         te.workflow_run_id, r.workflow_template_id, \
         r.workflow_template_revision_id, r.conversation_id, \
         COUNT(*) AS n FROM transition_executions te \
         JOIN workflow_runs r ON r.id = te.workflow_run_id \
         WHERE r.owner_id = ? AND r.mode = 'live' AND te.status = 'failed' \
         GROUP BY te.transition_key, te.handler_key, te.error_class, \
         te.workflow_run_id, r.workflow_template_id, \
         r.workflow_template_revision_id, r.conversation_id LIMIT 1000",
        &[json!(owner_id)],
    )
    .await?;
    let mut by_transition: HashMap<String, Value> = HashMap::new();
    for t in &transitions {
        let key = fingerprint(&[
            "transition_failed",
            t["workflow_template_id"].as_str().unwrap_or_default(),
            t["transition_key"].as_str().unwrap_or_default(),
            t["handler_key"].as_str().unwrap_or_default(),
            t["error_class"].as_str().unwrap_or_default(),
        ]);
        let entry = by_transition.entry(key.clone()).or_insert_with(|| {
            json!({
                "fingerprint": key, "kind": "transition_failed",
                "workflow_template_id": t["workflow_template_id"],
                "workflow_template_revision_id": t["workflow_template_revision_id"],
                "workflow_run_id": t["workflow_run_id"],
                "proposal_id": Value::Null,
                "conversation_id": t["conversation_id"],
                "transition_key": t["transition_key"],
                "handler_key": t["handler_key"],
                "occurrences": 0,
                "detail": {"error_class": t["error_class"]},
            })
        });
        entry["occurrences"] =
            json!(entry["occurrences"].as_i64().unwrap_or(0) + t["n"].as_i64().unwrap_or(1));
    }
    for (_, mut signal) in by_transition {
        signal["summary"] = json!(format!(
            "transition {} ({}) failed {} time(s) with error class {}",
            signal["transition_key"].as_str().unwrap_or("?"),
            signal["handler_key"].as_str().unwrap_or("?"),
            signal["occurrences"],
            signal["detail"]["error_class"]
                .as_str()
                .unwrap_or("unknown")
        ));
        signals.push(signal);
    }
    // Edited after run: a newer published revision exists for a
    // template that had already been run — the edit is feedback
    // that the previous revision was not right.
    let edited = fetch_all(
        &st.pool,
        "SELECT rev.workflow_template_id, rev.id AS revision_id, \
         rev.revision, rev.created_at FROM workflow_template_revisions rev \
         JOIN workflow_templates t ON t.id = rev.workflow_template_id \
         WHERE t.owner_id = ? AND rev.status = 'published' AND rev.revision > 1 \
         AND EXISTS (SELECT 1 FROM workflow_runs r \
                     WHERE r.workflow_template_id = rev.workflow_template_id \
                     AND r.template_revision < rev.revision \
                     AND r.created_at < rev.created_at) \
         ORDER BY rev.created_at DESC LIMIT 200",
        &[json!(owner_id)],
    )
    .await?;
    for rev in &edited {
        signals.push(json!({
            "fingerprint": fingerprint(&[
                "edited_after_run",
                rev["workflow_template_id"].as_str().unwrap_or_default(),
                rev["revision_id"].as_str().unwrap_or_default(),
            ]),
            "kind": "edited_after_run",
            "workflow_template_id": rev["workflow_template_id"],
            "workflow_template_revision_id": rev["revision_id"],
            "workflow_run_id": Value::Null, "proposal_id": Value::Null,
            "conversation_id": Value::Null,
            "transition_key": Value::Null, "handler_key": Value::Null,
            "occurrences": 1,
            "summary": format!(
                "workflow was edited to revision {} after earlier \
                 revision(s) had been run; check the edit addressed \
                 the run outcomes",
                rev["revision"]),
            "detail": {"revision": rev["revision"], "edited_at": rev["created_at"]},
        }));
    }
    // Revised proposals + failed autonomous conversions.
    let revised = fetch_all(
        &st.pool,
        "SELECT p.id, p.conversation_id, p.workflow_template_id, \
         COUNT(*) AS n FROM workflow_definition_events e \
         JOIN workflow_proposals p ON p.id = e.proposal_id \
         WHERE p.owner_id = ? AND e.kind = 'WorkflowDefinitionRevised' \
         GROUP BY p.id, p.conversation_id, p.workflow_template_id LIMIT 200",
        &[json!(owner_id)],
    )
    .await?;
    for p in &revised {
        signals.push(json!({
            "fingerprint": fingerprint(&[
                "proposal_revised", p["id"].as_str().unwrap_or_default()]),
            "kind": "proposal_revised",
            "workflow_template_id": p["workflow_template_id"],
            "workflow_template_revision_id": Value::Null,
            "workflow_run_id": Value::Null, "proposal_id": p["id"],
            "conversation_id": p["conversation_id"],
            "transition_key": Value::Null, "handler_key": Value::Null,
            "occurrences": p["n"],
            "summary": format!(
                "conversion proposal was revised {} time(s) before \
                 publish; the first conversion did not match intent",
                p["n"]),
            "detail": {},
        }));
    }
    let autonomous = fetch_all(
        &st.pool,
        "SELECT id, proposal_id, conversation_id, status, failure_json \
         FROM workflow_autonomous_conversions \
         WHERE owner_id = ? AND status IN ('failed', 'inconclusive') \
         ORDER BY created_at DESC LIMIT 200",
        &[json!(owner_id)],
    )
    .await?;
    let mut by_auto: HashMap<String, Value> = HashMap::new();
    for a in &autonomous {
        let key = fingerprint(&[
            "autonomous_failed",
            a["proposal_id"].as_str().unwrap_or_default(),
            a["status"].as_str().unwrap_or_default(),
        ]);
        let entry = by_auto.entry(key.clone()).or_insert_with(|| {
            json!({
                "fingerprint": key, "kind": "autonomous_failed",
                "workflow_template_id": Value::Null,
                "workflow_template_revision_id": Value::Null,
                "workflow_run_id": Value::Null,
                "proposal_id": a["proposal_id"],
                "conversation_id": a["conversation_id"],
                "transition_key": Value::Null, "handler_key": Value::Null,
                "occurrences": 0,
                "detail": {"latest_failure": a["failure_json"]},
            })
        });
        entry["occurrences"] = json!(entry["occurrences"].as_i64().unwrap_or(0) + 1);
    }
    for (_, mut signal) in by_auto {
        signal["summary"] = json!(format!(
            "autonomous conversion did not reach an equivalence pass \
             {} time(s) for this proposal: {}",
            signal["occurrences"],
            signal["detail"]["latest_failure"]["message"]
                .as_str()
                .unwrap_or("(no message)")
        ));
        signals.push(signal);
    }

    let mut created = 0usize;
    for signal in &signals {
        if upsert_signal(st, owner_id, signal).await? {
            created += 1;
        }
    }
    Ok(json!({
        "collected": signals.len(),
        "created": created,
        "kinds": raxor_workflow::r3::count_by_kind(
            &signals.iter()
                .filter_map(|s| s["kind"].as_str().map(str::to_string))
                .collect::<Vec<_>>()),
    }))
}

fn signal_view(row: &Value) -> Value {
    json!({
        "id": row["id"], "kind": row["kind"], "status": row["status"],
        "summary": row["summary"], "detail": row["detail_json"],
        "occurrences": row["occurrences"],
        "workflow_template_id": row["workflow_template_id"],
        "workflow_template_revision_id": row["workflow_template_revision_id"],
        "workflow_run_id": row["workflow_run_id"],
        "proposal_id": row["proposal_id"],
        "conversation_id": row["conversation_id"],
        "transition_key": row["transition_key"],
        "handler_key": row["handler_key"],
        "created_at": row["created_at"], "updated_at": row["updated_at"],
    })
}

/// Open signals relevant to a proposal (itself + its target
/// template), freshly collected. Feeds the autonomous reviser
/// prompt and the enhancement response.
pub(crate) async fn open_signals_for(
    st: &AppState,
    owner_id: &str,
    proposal: &Value,
) -> Vec<Value> {
    let _ = collect_outcome_signals(st, owner_id).await;
    let rows = fetch_all(
        &st.pool,
        "SELECT * FROM workflow_outcome_signals WHERE owner_id = ? \
         AND status = 'open' AND (proposal_id = ? \
         OR (workflow_template_id IS NOT NULL \
             AND workflow_template_id = ?)) \
         ORDER BY occurrences DESC, updated_at DESC LIMIT 10",
        &[
            json!(owner_id),
            proposal["id"].clone(),
            proposal["target_template_id"].clone(),
        ],
    )
    .await
    .unwrap_or_default();
    rows.iter().map(signal_view).collect()
}

pub async fn collect_signals(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let result = collect_outcome_signals(&st, &owner_id).await?;
    Ok(Json(result).into_response())
}

pub async fn list_signals(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let mut sql = "SELECT * FROM workflow_outcome_signals WHERE owner_id = ?".to_string();
    let mut binds = vec![json!(owner_id)];
    for (param, column) in [
        ("status", "status"),
        ("kind", "kind"),
        ("workflow_template_id", "workflow_template_id"),
        ("proposal_id", "proposal_id"),
    ] {
        if let Some(value) = q.get(param) {
            sql.push_str(&format!(" AND {column} = ?"));
            binds.push(json!(value));
        }
    }
    sql.push_str(" ORDER BY occurrences DESC, updated_at DESC LIMIT 200");
    let rows = fetch_all(&st.pool, &sql, &binds).await?;
    Ok(Json(json!({
        "items": rows.iter().map(signal_view).collect::<Vec<_>>()
    }))
    .into_response())
}

async fn set_signal_status(st: &AppState, owner_id: &str, id: &str, status: &str) -> ApiResult {
    let row = fetch_one(
        &st.pool,
        "SELECT * FROM workflow_outcome_signals WHERE id = ? AND owner_id = ?",
        &[json!(id), json!(owner_id)],
    )
    .await?
    .ok_or_else(|| not_found("outcome signal"))?;
    crate::db::execute(
        &st.pool,
        "UPDATE workflow_outcome_signals SET status = ?, updated_at = ? \
         WHERE id = ?",
        &[json!(status), json!(now_rfc3339()), json!(id)],
    )
    .await?;
    let mut view = signal_view(&row);
    view["status"] = json!(status);
    Ok(Json(view).into_response())
}

pub async fn acknowledge_signal(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    set_signal_status(&st, &owner_id, &id, "acknowledged").await
}

pub async fn resolve_signal(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    set_signal_status(&st, &owner_id, &id, "resolved").await
}

// ---------- (b) pattern mining ----------

fn tool_step(part: &Value) -> Option<SequenceStep> {
    if part["type"] != "tool-call" {
        return None;
    }
    let name = part["toolName"]
        .as_str()
        .or_else(|| part["tool_name"].as_str())
        .or_else(|| part["name"].as_str())?
        .trim()
        .to_string();
    // Synthetic progress parts (autonomous conversion, workflow
    // run projection) are RAXOR bookkeeping, not user tool use.
    if name.is_empty()
        || name.starts_with("autonomous_conversion.")
        || name.starts_with("workflow.")
        || name.contains('\n')
    {
        return None;
    }
    let success = if part["isError"] == json!(true)
        || part["result"]["isError"] == json!(true)
        || part["result"]["error"].is_string()
    {
        Some(false)
    } else if !part["result"].is_null() {
        Some(true)
    } else {
        None
    };
    Some(SequenceStep { name, success })
}

async fn mining_sources(
    st: &AppState,
    owner_id: &str,
    include_conversations: bool,
    include_runs: bool,
) -> Result<Vec<SequenceSource>, ApiError> {
    let mut sources = Vec::new();
    if include_conversations {
        // Conversations carry owner_id 'local' in the single-owner
        // local model (see routes); workflow data is keyed by the
        // API-key owner. Mine both, like conversion does.
        let messages = fetch_all(
            &st.pool,
            "SELECT m.conversation_id, m.parts_json FROM messages m \
             JOIN conversations c ON c.id = m.conversation_id \
             WHERE (c.owner_id = ? OR c.owner_id = 'local') \
             ORDER BY m.conversation_id, m.sequence, m.created_at LIMIT 20000",
            &[json!(owner_id)],
        )
        .await?;
        let mut by_conv: HashMap<String, Vec<SequenceStep>> = HashMap::new();
        let mut order: Vec<String> = Vec::new();
        for message in &messages {
            let conv = message["conversation_id"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            if !by_conv.contains_key(&conv) {
                order.push(conv.clone());
            }
            let steps = by_conv.entry(conv).or_default();
            if let Some(parts) = message["parts_json"].as_array() {
                steps.extend(parts.iter().filter_map(tool_step));
            }
        }
        for conv in order {
            let steps = by_conv.remove(&conv).unwrap_or_default();
            if steps.len() >= 2 {
                sources.push(SequenceSource {
                    source_kind: "conversation".into(),
                    source_id: conv.clone(),
                    conversation_id: Some(conv),
                    steps,
                });
            }
        }
    }
    if include_runs {
        let executions = fetch_all(
            &st.pool,
            "SELECT te.workflow_run_id, te.handler_key, te.status, \
             r.conversation_id FROM transition_executions te \
             JOIN workflow_runs r ON r.id = te.workflow_run_id \
             WHERE r.owner_id = ? AND r.mode = 'live' \
             ORDER BY te.workflow_run_id, te.created_at LIMIT 20000",
            &[json!(owner_id)],
        )
        .await?;
        let mut by_run: HashMap<String, (Option<String>, Vec<SequenceStep>)> = HashMap::new();
        let mut order: Vec<String> = Vec::new();
        for exec in &executions {
            let run = exec["workflow_run_id"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            if !by_run.contains_key(&run) {
                order.push(run.clone());
            }
            let entry = by_run.entry(run).or_insert_with(|| {
                (
                    exec["conversation_id"].as_str().map(str::to_string),
                    Vec::new(),
                )
            });
            entry.1.push(SequenceStep {
                name: exec["handler_key"].as_str().unwrap_or_default().to_string(),
                success: match exec["status"].as_str() {
                    Some("completed") => Some(true),
                    Some("failed") => Some(false),
                    _ => None,
                },
            });
        }
        for run in order {
            let (conversation_id, steps) = by_run.remove(&run).unwrap_or_default();
            if steps.len() >= 2 {
                sources.push(SequenceSource {
                    source_kind: "workflow_run".into(),
                    source_id: run,
                    conversation_id,
                    steps,
                });
            }
        }
    }
    Ok(sources)
}

fn candidate_view(row: &Value) -> Value {
    json!({
        "id": row["id"], "status": row["status"],
        "sequence": row["sequence_json"],
        "stats": row["stats_json"],
        "proposal_id": row["proposal_id"],
        "auto_publish": false,
        "created_at": row["created_at"], "updated_at": row["updated_at"],
    })
}

/// POST /api/v1/workflow-patterns/mine {min_frequency? (default 2),
/// min_length? (2), max_length? (4), include_conversations?,
/// include_runs?} — mine recurring sequences and persist them as
/// candidates with stats. Mining never creates or publishes a
/// workflow; converting a candidate is a separate explicit action.
pub async fn mine_patterns_endpoint(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let min_frequency = body["min_frequency"].as_u64().unwrap_or(2).clamp(2, 1000) as usize;
    let min_length = body["min_length"].as_u64().unwrap_or(2).clamp(2, 8) as usize;
    let max_length = body["max_length"]
        .as_u64()
        .unwrap_or(4)
        .clamp(min_length as u64, 8) as usize;
    let sources = mining_sources(
        &st,
        &owner_id,
        body["include_conversations"].as_bool().unwrap_or(true),
        body["include_runs"].as_bool().unwrap_or(true),
    )
    .await?;
    let patterns = mine_patterns(&sources, min_frequency, min_length, max_length);
    let now = now_rfc3339();
    let mut items = Vec::new();
    for pattern in &patterns {
        let fingerprint = pattern["fingerprint"].as_str().unwrap_or_default();
        let existing = fetch_one(
            &st.pool,
            "SELECT * FROM workflow_pattern_candidates \
             WHERE owner_id = ? AND fingerprint = ?",
            &[json!(owner_id), json!(fingerprint)],
        )
        .await?;
        let row = match existing {
            Some(row) => {
                crate::db::execute(
                    &st.pool,
                    "UPDATE workflow_pattern_candidates SET stats_json = ?, \
                     sequence_json = ?, updated_at = ? WHERE id = ?",
                    &[
                        json!(pattern.to_string()),
                        json!(pattern["sequence"].to_string()),
                        json!(now),
                        row["id"].clone(),
                    ],
                )
                .await?;
                fetch_one(
                    &st.pool,
                    "SELECT * FROM workflow_pattern_candidates WHERE id = ?",
                    &[row["id"].clone()],
                )
                .await?
                .unwrap_or(row)
            }
            None => {
                let id = new_id();
                crate::db::execute(
                    &st.pool,
                    "INSERT INTO workflow_pattern_candidates (id, owner_id, \
                     fingerprint, sequence_json, stats_json, status, \
                     created_at, updated_at) \
                     VALUES (?,?,?,?,?,'proposed',?,?)",
                    &[
                        json!(id),
                        json!(owner_id),
                        json!(fingerprint),
                        json!(pattern["sequence"].to_string()),
                        json!(pattern.to_string()),
                        json!(now.clone()),
                        json!(now),
                    ],
                )
                .await?;
                fetch_one(
                    &st.pool,
                    "SELECT * FROM workflow_pattern_candidates WHERE id = ?",
                    &[json!(id)],
                )
                .await?
                .ok_or_else(|| err(StatusCode::INTERNAL_SERVER_ERROR, "candidate insert failed"))?
            }
        };
        items.push(candidate_view(&row));
    }
    Ok(Json(json!({
        "items": items,
        "sources_scanned": sources.len(),
        "min_frequency": min_frequency,
        "note": "candidates are suggestions only; nothing was created \
                 or published — convert one explicitly to a proposal",
    }))
    .into_response())
}

pub async fn list_patterns(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let mut sql = "SELECT * FROM workflow_pattern_candidates WHERE owner_id = ?".to_string();
    let mut binds = vec![json!(owner_id)];
    if let Some(status) = q.get("status") {
        sql.push_str(" AND status = ?");
        binds.push(json!(status));
    }
    sql.push_str(" ORDER BY updated_at DESC LIMIT 200");
    let rows = fetch_all(&st.pool, &sql, &binds).await?;
    Ok(Json(json!({
        "items": rows.iter().map(candidate_view).collect::<Vec<_>>()
    }))
    .into_response())
}

async fn owned_candidate(st: &AppState, owner_id: &str, id: &str) -> Result<Value, ApiError> {
    fetch_one(
        &st.pool,
        "SELECT * FROM workflow_pattern_candidates WHERE id = ? AND owner_id = ?",
        &[json!(id), json!(owner_id)],
    )
    .await?
    .ok_or_else(|| not_found("pattern candidate"))
}

pub async fn dismiss_pattern(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let row = owned_candidate(&st, &owner_id, &id).await?;
    if row["status"] == "converted" {
        return Err(err(
            StatusCode::CONFLICT,
            "candidate already converted to a proposal",
        ));
    }
    crate::db::execute(
        &st.pool,
        "UPDATE workflow_pattern_candidates SET status = 'dismissed', \
         updated_at = ? WHERE id = ?",
        &[json!(now_rfc3339()), json!(id)],
    )
    .await?;
    let mut view = candidate_view(&row);
    view["status"] = json!("dismissed");
    Ok(Json(view).into_response())
}

/// POST /api/v1/workflow-patterns/{id}/propose {name?, profile_id?}
/// — explicit opt-in: turn a candidate into a reviewable workflow
/// proposal (agent_task chain, review flags set). Publishing is a
/// further reviewed step; mining never auto-publishes.
pub async fn propose_pattern(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let candidate = owned_candidate(&st, &owner_id, &id).await?;
    if candidate["status"] == "converted" {
        if let Some(proposal_id) = candidate["proposal_id"].as_str() {
            let proposal = owned_proposal(&st, &owner_id, proposal_id).await?;
            return Ok(Json(proposal_view(&proposal)).into_response());
        }
    }
    if candidate["status"] == "dismissed" {
        return Err(err(
            StatusCode::CONFLICT,
            "candidate was dismissed; re-mine to reconsider it",
        ));
    }
    let sequence: Vec<String> = candidate["sequence_json"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if sequence.len() < 2 {
        return Err(err(StatusCode::CONFLICT, "candidate sequence is too short"));
    }
    let conversation_id = candidate["stats_json"]["examples"]
        .as_array()
        .and_then(|examples| {
            examples
                .iter()
                .find_map(|e| e["conversation_id"].as_str().map(str::to_string))
        })
        .ok_or_else(|| {
            err(
                StatusCode::CONFLICT,
                "candidate has no example conversation to anchor a proposal",
            )
        })?;
    let source = resolve_source_scope(
        &st,
        &conversation_id,
        &json!({"kind": "branch", "branch_id": Value::Null}),
    )
    .await?;
    let definition_json = pattern_definition(&sequence, body["profile_id"].as_str());
    let current = crate::handler_registry::current_registered(&st, &owner_id).await?;
    let definition =
        raxor_workflow::template::parse_template_with_handlers(&definition_json, &current)
            .map_err(crate::workflows::typed_errors)?;
    raxor_workflow::template::validate_template_with_handlers(&definition, &current)
        .map_err(crate::workflows::typed_errors)?;
    let classifications: Vec<TransitionClassification> = definition
        .transitions
        .iter()
        .enumerate()
        .map(|(i, t)| TransitionClassification {
            transition_key: t.key.clone(),
            handler_key: t.handler_key.clone(),
            effect_class: if t.handler_key == "raxor.agent_task" {
                EffectClass::ExternalNonIdempotent
            } else {
                EffectClass::Pure
            },
            idempotency_policy: Some("no_blind_retry".into()),
            max_attempts: 1,
            requires_user_review: t.handler_key == "raxor.agent_task",
            review_reasons: if t.handler_key == "raxor.agent_task" {
                vec![format!(
                    "mined step '{}' runs as an agent task; review the \
                     instruction before publish",
                    sequence.get(i).map(|s| s.as_str()).unwrap_or("")
                )]
            } else {
                vec![]
            },
            source_refs: vec![json!({
                "pattern_candidate_id": id,
                "examples": candidate["stats_json"]["examples"],
            })],
            annotations: vec![json!({
                "note": "synthesized from a mined recurring sequence; \
                         stats in the pattern candidate",
                "stats": candidate["stats_json"],
            })],
        })
        .collect();
    let compiled = CompiledProposal {
        definition,
        classifications,
        executors: vec!["raxor.agent_task".into(), "builtin.map".into()],
        permissions: vec!["external_non_idempotent".into()],
        warnings: vec![format!(
            "mined pattern {} ({} occurrence(s)); review each step \
             before publishing — mining never auto-publishes",
            sequence.join(" -> "),
            candidate["stats_json"]["occurrences"]
        )],
    };
    let draft = ProposalDraft {
        compiled: Some(compiled),
        errors: vec![],
        source_kind: "pattern_mining",
    };
    let name = body["name"]
        .as_str()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s.chars().count() <= 200)
        .unwrap_or_else(|| format!("Pattern: {}", sequence.join(" -> ")));
    let meta = ProposalMeta {
        kind: "pattern",
        target_template_id: None,
        target_revision_id: None,
        diff: None,
        pattern_candidate_id: Some(id.clone()),
    };
    let row = insert_proposal(&st, &owner_id, &name, &source, &draft, &meta).await?;
    crate::db::execute(
        &st.pool,
        "UPDATE workflow_pattern_candidates SET status = 'converted', \
         proposal_id = ?, updated_at = ? WHERE id = ?",
        &[row["id"].clone(), json!(now_rfc3339()), json!(id)],
    )
    .await?;
    Ok((StatusCode::CREATED, Json(proposal_view(&row))).into_response())
}

// ---------- (d) script-handler adaptation ----------

fn adaptation_view(row: &Value) -> Value {
    json!({
        "id": row["id"], "status": row["status"],
        "language": row["language"], "interpreter": row["interpreter"],
        "already_contract": row["already_contract"].as_i64().unwrap_or(0) != 0,
        "notes": row["notes_json"],
        "original_source": row["original_source"],
        "adapted_source": row["adapted_source"],
        "repo_id": row["repo_id"], "handler_key": row["handler_key"],
        "branch": row["branch"], "draft_path": row["draft_path"],
        "worktree_path": row["worktree_path"],
        "test_input": row["test_input_json"],
        "test_result": row["test_result_json"],
        "committed": row["committed"].as_i64().unwrap_or(0) != 0,
        "pinned": row["pinned"].as_i64().unwrap_or(0) != 0,
        "commit_sha": row["commit_sha"], "pin": row["pin_json"],
        "pushed": false,
        "conversation_id": row["conversation_id"],
        "proposal_id": row["proposal_id"],
        "created_at": row["created_at"], "updated_at": row["updated_at"],
    })
}

async fn owned_adaptation(st: &AppState, owner_id: &str, id: &str) -> Result<Value, ApiError> {
    fetch_one(
        &st.pool,
        "SELECT * FROM script_handler_adaptations WHERE id = ? AND owner_id = ?",
        &[json!(id), json!(owner_id)],
    )
    .await?
    .ok_or_else(|| not_found("script handler adaptation"))
}

/// Run an adapted script once against the envelope contract in an
/// isolated temp dir (cleared env except PATH, 15s timeout).
/// Pass = exit 0 + one JSON object on stdout + expected match
/// when an expectation was supplied.
async fn run_adaptation_test(
    st: &AppState,
    adaptation_id: &str,
    language: &str,
    source: &str,
    test_input: &Value,
    expected_text: Option<&str>,
    expected_output: Option<&Value>,
) -> Value {
    let entry = match language {
        "python" => "main.py",
        "typescript" => "main.ts",
        _ => "main.sh",
    };
    let interpreter = match language {
        "python" => "python3",
        "typescript" => "node",
        _ => "bash",
    };
    let dir = st
        .cfg
        .lake_dir
        .join("r3-adaptation-tests")
        .join(adaptation_id);
    let setup = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(dir.join(entry), source));
    if let Err(e) = setup {
        return json!({"passed": false, "error": format!("test setup failed: {e}")});
    }
    let envelope = json!({
        "input": test_input, "args": {}, "params": {},
        "inputs": {}, "context": {"adaptation_test": true},
    });
    // RSI R4: adaptation tests run untrusted adapted code, so
    // they spawn through the sandboxed executor too (fail-closed
    // when policy requires an unavailable sandbox).
    let mut prepared = match crate::sandbox::SandboxExecutor::new(st.cfg.sandbox.clone()).prepare(
        &crate::sandbox::ExecutionRequest {
            kind: crate::sandbox::ExecutionKind::AdaptationTest,
            program: interpreter.to_string(),
            args: vec![dir.join(entry).to_string_lossy().to_string()],
            cwd: dir.clone(),
            env: vec![("HOME".into(), dir.to_string_lossy().to_string())],
            fs: crate::sandbox::FsAccess {
                read_write: vec![dir.clone()],
                read_only: vec![],
            },
            network_declared: false,
            timeout_ms: Some(15_000),
            max_output_bytes: None,
        },
    ) {
        Ok(prepared) => prepared,
        Err(e) => {
            return json!({"passed": false, "error": e.to_string()});
        }
    };
    let timeout = Duration::from_millis(prepared.effective_timeout_ms.unwrap_or(15_000));
    prepared
        .command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let run = async {
        let mut child = prepared.command.spawn().map_err(|e| e.to_string())?;
        if let Some(mut stdin) = child.stdin.take() {
            use tokio::io::AsyncWriteExt;
            let _ = stdin.write_all(envelope.to_string().as_bytes()).await;
        }
        child.wait_with_output().await.map_err(|e| e.to_string())
    };
    let output = match tokio::time::timeout(timeout, run).await {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => {
            return json!({"passed": false, "error": format!("spawn failed: {e}")});
        }
        Err(_) => {
            return json!({"passed": false, "error": format!("adapted script timed out after {}ms", timeout.as_millis())});
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let parsed: Option<Value> = serde_json::from_str(stdout.trim()).ok();
    let mut reasons: Vec<String> = Vec::new();
    if !output.status.success() {
        reasons.push(format!("exit code {}", output.status.code().unwrap_or(-1)));
    }
    let Some(parsed) = parsed.filter(|v| v.is_object()) else {
        reasons.push("stdout is not one JSON object (handler contract)".into());
        return json!({
            "passed": false, "exit_code": output.status.code(),
            "stdout": stdout.chars().take(4000).collect::<String>(),
            "stderr": stderr.chars().take(4000).collect::<String>(),
            "reasons": reasons, "envelope": envelope,
        });
    };
    if let Some(expected) = expected_output {
        let (pass, detail) = crate::autonomous::exact_compare(expected, &parsed);
        if !pass {
            reasons.push(format!("expected_output mismatch: {detail}"));
        }
    }
    if let Some(expected) = expected_text {
        let actual = parsed["text"].as_str().unwrap_or_default();
        if crate::autonomous::normalize_text(actual) != crate::autonomous::normalize_text(expected)
        {
            reasons.push(format!(
                "expected_text mismatch: expected {expected:?}, got {actual:?}"
            ));
        }
    }
    json!({
        "passed": reasons.is_empty(),
        "exit_code": output.status.code(),
        "output": parsed,
        "stdout": stdout.chars().take(4000).collect::<String>(),
        "stderr": stderr.chars().take(4000).collect::<String>(),
        "reasons": reasons,
        "envelope": envelope,
    })
}

async fn persist_test_result(
    st: &AppState,
    id: &str,
    test_input: &Value,
    result: &Value,
) -> Result<Value, ApiError> {
    let status = if result["passed"] == json!(true) {
        "tested"
    } else {
        "test_failed"
    };
    crate::db::execute(
        &st.pool,
        "UPDATE script_handler_adaptations SET test_input_json = ?, \
         test_result_json = ?, status = CASE WHEN committed = 1 \
         THEN status ELSE ? END, updated_at = ? WHERE id = ?",
        &[
            json!(test_input.to_string()),
            json!(result.to_string()),
            json!(status),
            json!(now_rfc3339()),
            json!(id),
        ],
    )
    .await?;
    fetch_one(
        &st.pool,
        "SELECT * FROM script_handler_adaptations WHERE id = ?",
        &[json!(id)],
    )
    .await?
    .ok_or_else(|| not_found("script handler adaptation"))
}

/// POST /api/v1/script-handler-adaptations
/// {command? | source+language, namespace?, name?, description?,
///  effect_class?, permissions?, test_input?, expected_text?,
///  expected_output?, conversation_id?, proposal_id?}
/// Adapt a recovered heredoc/inline script to the handler
/// contract, write it as an uncommitted draft in the local
/// handler repo, and test it. Nothing is committed, pinned, or
/// pushed; that needs POST .../{id}/commit-pin {confirm:true}.
pub async fn create_adaptation(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    // Resolve the original script: explicit source+language, or
    // detected from a shell command (heredoc / -c / -e).
    let (language, interpreter, original) = if let Some(source) =
        body["source"].as_str().filter(|s| !s.trim().is_empty())
    {
        let language = body["language"].as_str().unwrap_or("").to_string();
        if !matches!(language.as_str(), "python" | "typescript" | "bash") {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "language must be python|typescript|bash when source is given",
            ));
        }
        (
            language,
            body["interpreter"].as_str().map(str::to_string),
            source.to_string(),
        )
    } else if let Some(command) = body["command"].as_str().filter(|s| !s.trim().is_empty()) {
        let draft =
            raxor_workflow::conversion::detect_script_draft(command, &json!({"command": command}))
                .ok_or_else(|| {
                    err(
                        StatusCode::BAD_REQUEST,
                        "no heredoc/inline python/bash/node script detected in command; \
                     pass source+language explicitly",
                    )
                })?;
        if draft.truncated {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "recovered script may be truncated (unclosed heredoc or \
                     size cap); pass the full source+language explicitly",
            ));
        }
        (
            draft.language.to_string(),
            Some(draft.interpreter),
            draft.source,
        )
    } else {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "command (heredoc/inline) or source+language is required",
        ));
    };
    let adapted =
        adapt_script(&language, &original).map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    let namespace = body["namespace"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("local.adapted")
        .to_string();
    let name = body["name"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(handler_name_slug)
        .unwrap_or_else(|| {
            handler_name_slug(
                original
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("adapted-script"),
            )
        });
    let description = body["description"]
        .as_str()
        .unwrap_or("Adapted from a recovered heredoc/inline script (RSI R3)")
        .to_string();
    let test_input = body
        .get("test_input")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));
    // Draft in the local handler repo: uncommitted branch only.
    let draft_body = json!({
        "namespace": namespace,
        "name": name,
        "language": language,
        "source": adapted.source,
        "description": description,
        "effect_class": body["effect_class"].as_str().unwrap_or("local_idempotent"),
        "mutating": body["mutating"].as_bool().unwrap_or(false),
        "permissions": body.get("permissions").cloned()
            .unwrap_or_else(|| json!({"network": false, "workspace": "none"})),
        "input_schema": {"type": "object", "properties": {
            "text": {"type": "string"}, "stdin": {"type": "string"},
            "argv": {"type": "array"}}},
        "output_schema": {"type": "object"},
        "tags": ["adapted", "r3"],
        "test_input": test_input,
    });
    let (_, draft) = crate::handler_registry::create_draft_value(
        &st,
        &owner_id,
        crate::handler_registry::LOCAL_REPO_ID,
        &draft_body,
    )
    .await?;
    let id = new_id();
    let now = now_rfc3339();
    crate::db::execute(
        &st.pool,
        "INSERT INTO script_handler_adaptations (id, owner_id, \
         conversation_id, proposal_id, language, interpreter, \
         original_source, adapted_source, already_contract, \
         notes_json, repo_id, handler_key, branch, draft_path, \
         worktree_path, test_input_json, status, created_at, \
         updated_at) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,'draft',?,?)",
        &[
            json!(id),
            json!(owner_id),
            body["conversation_id"].clone(),
            body["proposal_id"].clone(),
            json!(language),
            interpreter.map(|i| json!(i)).unwrap_or(Value::Null),
            json!(original),
            json!(adapted.source),
            json!(if adapted.already_contract { 1 } else { 0 }),
            json!(serde_json::to_string(&adapted.notes).unwrap_or_default()),
            json!(crate::handler_registry::LOCAL_REPO_ID),
            draft["handler_key"].clone(),
            draft["branch"].clone(),
            draft["path"].clone(),
            draft["worktree_path"].clone(),
            json!(test_input.to_string()),
            json!(now.clone()),
            json!(now),
        ],
    )
    .await?;
    let result = run_adaptation_test(
        &st,
        &id,
        &language,
        &adapted.source,
        &test_input,
        body["expected_text"].as_str(),
        body.get("expected_output").filter(|v| !v.is_null()),
    )
    .await;
    let row = persist_test_result(&st, &id, &test_input, &result).await?;
    let mut view = adaptation_view(&row);
    view["draft"] = draft;
    view["next_action"] = json!(
        "review the draft in the local handler repo; commit+pin only \
         via POST /script-handler-adaptations/{id}/commit-pin \
         {\"confirm\": true} (never pushed automatically)"
    );
    Ok((StatusCode::CREATED, Json(view)).into_response())
}

pub async fn list_adaptations(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let rows = fetch_all(
        &st.pool,
        "SELECT * FROM script_handler_adaptations WHERE owner_id = ? \
         ORDER BY created_at DESC LIMIT 200",
        &[json!(owner_id)],
    )
    .await?;
    Ok(Json(json!({
        "items": rows.iter().map(adaptation_view).collect::<Vec<_>>()
    }))
    .into_response())
}

pub async fn get_adaptation(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let row = owned_adaptation(&st, &owner_id, &id).await?;
    Ok(Json(adaptation_view(&row)).into_response())
}

/// POST /api/v1/script-handler-adaptations/{id}/test
/// {test_input?, expected_text?, expected_output?} — re-run the
/// contract test without touching git.
pub async fn test_adaptation(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let row = owned_adaptation(&st, &owner_id, &id).await?;
    let test_input = body
        .get("test_input")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(|| row["test_input_json"].clone());
    let result = run_adaptation_test(
        &st,
        &id,
        row["language"].as_str().unwrap_or("bash"),
        row["adapted_source"].as_str().unwrap_or_default(),
        &test_input,
        body["expected_text"].as_str(),
        body.get("expected_output").filter(|v| !v.is_null()),
    )
    .await;
    let row = persist_test_result(&st, &id, &test_input, &result).await?;
    Ok(Json(adaptation_view(&row)).into_response())
}

/// POST /api/v1/script-handler-adaptations/{id}/commit-pin
/// {confirm: true, force?, message?} — the explicit user action
/// that commits the draft into the local handler repo and pins it
/// (registry activation). Never pushes. A failed contract test
/// blocks unless force=true is also explicit.
pub async fn commit_pin_adaptation(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    if body["confirm"] != json!(true) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "commit-pin requires {\"confirm\": true}: committing and \
             pinning an adapted handler is an explicit user action, \
             never automatic",
        ));
    }
    let row = owned_adaptation(&st, &owner_id, &id).await?;
    if row["committed"].as_i64().unwrap_or(0) != 0 {
        return Ok(Json(adaptation_view(&row)).into_response());
    }
    if row["status"] == "test_failed" && body["force"] != json!(true) {
        return Err(err(
            StatusCode::CONFLICT,
            "adaptation contract test failed; fix it or pass \
             {\"confirm\": true, \"force\": true} to commit anyway",
        ));
    }
    let message = body["message"]
        .as_str()
        .map(str::trim)
        .filter(|m| !m.is_empty() && m.len() <= 500)
        .map(str::to_string)
        .unwrap_or_else(|| {
            format!(
                "Add adapted handler {} (RSI R3)",
                row["handler_key"].as_str().unwrap_or("adapted")
            )
        });
    let committed = crate::handler_registry::commit_draft_and_activate(
        &st,
        &owner_id,
        row["repo_id"]
            .as_str()
            .unwrap_or(crate::handler_registry::LOCAL_REPO_ID),
        row["branch"].as_str().unwrap_or_default(),
        row["worktree_path"].as_str().unwrap_or_default(),
        row["handler_key"].as_str().unwrap_or_default(),
        &message,
    )
    .await?;
    crate::db::execute(
        &st.pool,
        "UPDATE script_handler_adaptations SET status = 'committed', \
         committed = 1, pinned = ?, commit_sha = ?, pin_json = ?, \
         updated_at = ? WHERE id = ?",
        &[
            json!(if committed["pinned"] == json!(true) {
                1
            } else {
                0
            }),
            committed["commit"].clone(),
            json!(committed["pin"].to_string()),
            json!(now_rfc3339()),
            json!(id),
        ],
    )
    .await?;
    let row = owned_adaptation(&st, &owner_id, &id).await?;
    let mut view = adaptation_view(&row);
    view["commit_result"] = committed;
    Ok(Json(view).into_response())
}

// Keep canonical_json referenced for fingerprint stability docs.
#[allow(dead_code)]
fn _fingerprint_note(v: &Value) -> String {
    sha256_hex(canonical_json(v).as_bytes())
}
