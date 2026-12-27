//! Typed token lake API + storage (RSI-PLAN §5, Wave 4).
//!
//! Canonical append-only storage for Source/TranscriptSpan/Claim/
//! Entity/FeatureRow/Artifact tokens (color sets), owner-scoped,
//! workflow-flag gated like the rest. Pure validation/tier/export
//! logic lives in `raxor_workflow::token_lake`; this module is
//! storage + HTTP + the `raxor.lake_put`/`raxor.lake_query`
//! workflow-handler producers, so panels are fed by real
//! transitions, not only by API writes.
//!
//! Point-in-time: `known_at <= as_of` always applied when `as_of`
//! is given; reconstruction-labelled rows are excluded from
//! as_of queries unless `include_reconstructed=true`.
//! Append-only is enforced by DB triggers (migration 0028) and
//! by having no update/delete endpoints: correction is a new
//! token + `supersedes` link.
//! Export: JSONL/CSV/Qlib with manifest — **not Parquet** (no
//! parquet dependency; labelled in the manifest).

use crate::auth::AuthIdentity;
use crate::db::{fetch_all, fetch_one};
use crate::routes::{err, not_found, ApiError, ApiResult};
use crate::workflows::{gate, owner, Claim};
use crate::AppState;
use axum::{
    extract::{Extension, Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use raxor_core::{new_id, now_rfc3339};
use raxor_workflow::template::HandlerFailure;
use raxor_workflow::token_lake::{
    color_schemas, normalize_ts, render_export, render_qlib, tier_guard, token_content_hash,
    validate_payload, ExportManifest, Producer,
};
use serde_json::{json, Value};
use std::collections::HashMap;

async fn seed_color_schemas(st: &AppState) {
    for cs in color_schemas() {
        let _ = crate::db::execute(
            &st.pool,
            "INSERT INTO lake_color_schemas (color, version, schema_json, created_at) \
             VALUES (?,?,?,?) ON CONFLICT(color, version) DO NOTHING",
            &[
                json!(cs.color),
                json!(cs.version),
                json!(cs.schema.to_string()),
                json!(now_rfc3339()),
            ],
        )
        .await;
    }
}

fn token_view(row: &Value) -> Value {
    json!({
        "id": row["id"],
        "color": row["color"],
        "schema_version": row["schema_version"],
        "payload": row["payload_json"],
        "content_hash": row["content_hash"],
        "known_at": row["known_at"],
        "as_of": row["as_of"],
        "tier": row["tier"],
        "entity_id": row["entity_id"],
        "producer": {
            "kind": row["producer_kind"],
            "run_id": row["producer_run"],
            "transition": row["producer_transition"],
            "tier_raise_by": row["tier_raise_by"],
        },
        "reconstructed": row["reconstructed"].as_i64().unwrap_or(0) != 0,
        "created_at": row["created_at"],
    })
}

pub struct PutRequest {
    pub color: String,
    pub payload: Value,
    pub known_at: Option<String>,
    pub producer: Producer,
    /// (to_token_id, rel) links from the new token.
    pub links: Vec<(String, String)>,
    pub supersedes: Option<String>,
}

/// Core append-only put with schema + tier guards. Shared by the
/// HTTP API and the `raxor.lake_put` workflow handler.
pub async fn put_token(st: &AppState, owner_id: &str, req: PutRequest) -> Result<Value, ApiError> {
    seed_color_schemas(st).await;
    let errors = validate_payload(&req.color, &req.payload);
    if !errors.is_empty() {
        return Err(err(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("token payload invalid: {}", errors.join("; ")),
        ));
    }
    // Resolve superseded + linked claim tiers for the tier guard;
    // linked tokens must exist and belong to the owner.
    let mut superseded_tier: Option<String> = None;
    let mut links = req.links.clone();
    if let Some(supersedes) = &req.supersedes {
        links.push((supersedes.clone(), "supersedes".into()));
    }
    let mut linked_claim_tiers: Vec<String> = Vec::new();
    for (to_id, rel) in &links {
        let row = fetch_one(
            &st.pool,
            "SELECT * FROM lake_tokens WHERE id = ? AND owner_id = ?",
            &[json!(to_id), json!(owner_id)],
        )
        .await?
        .ok_or_else(|| {
            err(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("linked token {to_id} not found for this owner"),
            )
        })?;
        if rel == "supersedes" {
            superseded_tier = row["tier"].as_str().map(str::to_string);
        }
        if row["color"] == "Claim" {
            if let Some(t) = row["tier"].as_str() {
                linked_claim_tiers.push(t.to_string());
            }
        }
    }
    let errors = tier_guard(
        &req.color,
        &req.payload,
        &req.producer,
        superseded_tier.as_deref(),
        &linked_claim_tiers,
    );
    if !errors.is_empty() {
        return Err(err(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("tier guard: {}", errors.join("; ")),
        ));
    }
    let known_at = req
        .known_at
        .clone()
        .or_else(|| req.payload["known_at"].as_str().map(normalize_ts))
        .unwrap_or_else(now_rfc3339);
    let id = new_id();
    let reconstructed = req.payload["reconstructed"].as_bool().unwrap_or(false);
    crate::db::execute(
        &st.pool,
        "INSERT INTO lake_tokens (id, owner_id, color, schema_version, \
         payload_json, content_hash, known_at, as_of, tier, entity_id, \
         producer_kind, producer_run, producer_transition, tier_raise_by, \
         reconstructed, created_at) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        &[
            json!(id),
            json!(owner_id),
            json!(req.color),
            json!(raxor_workflow::token_lake::LAKE_SCHEMA_VERSION),
            json!(req.payload.to_string()),
            json!(token_content_hash(&req.color, &req.payload)),
            json!(known_at),
            req.payload["as_of"].clone(),
            req.payload["tier"].clone(),
            req.payload["entity_id"].clone(),
            json!(req.producer.kind),
            req.producer
                .run_id
                .as_ref()
                .map(|v| json!(v))
                .unwrap_or(Value::Null),
            req.producer
                .transition
                .as_ref()
                .map(|v| json!(v))
                .unwrap_or(Value::Null),
            req.producer
                .tier_raise_by
                .as_ref()
                .map(|v| json!(v))
                .unwrap_or(Value::Null),
            json!(if reconstructed { 1 } else { 0 }),
            json!(now_rfc3339()),
        ],
    )
    .await?;
    for (to_id, rel) in &links {
        crate::db::execute(
            &st.pool,
            "INSERT INTO lake_token_links (id, owner_id, from_id, to_id, rel, created_at) \
             VALUES (?,?,?,?,?,?) ON CONFLICT(from_id, to_id, rel) DO NOTHING",
            &[
                json!(new_id()),
                json!(owner_id),
                json!(id),
                json!(to_id),
                json!(rel),
                json!(now_rfc3339()),
            ],
        )
        .await?;
    }
    let row = fetch_one(
        &st.pool,
        "SELECT * FROM lake_tokens WHERE id = ?",
        &[json!(id)],
    )
    .await?
    .ok_or_else(|| err(StatusCode::INTERNAL_SERVER_ERROR, "token insert failed"))?;
    let mut view = token_view(&row);
    view["links"] = json!(links
        .iter()
        .map(|(to, rel)| json!({"to_id": to, "rel": rel}))
        .collect::<Vec<_>>());
    Ok(view)
}

pub struct QueryRequest {
    pub color: Option<String>,
    pub as_of: Option<String>,
    pub tier: Option<String>,
    pub entity_id: Option<String>,
    pub include_reconstructed: bool,
    pub limit: i64,
}

pub async fn query_tokens(
    st: &AppState,
    owner_id: &str,
    q: &QueryRequest,
) -> Result<Vec<Value>, ApiError> {
    seed_color_schemas(st).await;
    let mut sql = String::from("SELECT * FROM lake_tokens WHERE owner_id = ?");
    let mut binds: Vec<Value> = vec![json!(owner_id)];
    if let Some(color) = &q.color {
        sql.push_str(" AND color = ?");
        binds.push(json!(color));
    }
    if let Some(as_of) = &q.as_of {
        // Point-in-time honesty: only what was known by as_of.
        sql.push_str(" AND known_at <= ?");
        binds.push(json!(normalize_ts(as_of)));
        if !q.include_reconstructed {
            sql.push_str(" AND reconstructed = 0");
        }
    }
    if let Some(tier) = &q.tier {
        sql.push_str(" AND tier = ?");
        binds.push(json!(tier));
    }
    if let Some(entity_id) = &q.entity_id {
        sql.push_str(" AND entity_id = ?");
        binds.push(json!(entity_id));
    }
    sql.push_str(" ORDER BY known_at, created_at LIMIT ?");
    binds.push(json!(q.limit.clamp(1, 1000)));
    let rows = fetch_all(&st.pool, &sql, &binds).await?;
    Ok(rows.iter().map(token_view).collect())
}

/// GET /api/v1/token-lake/colors
pub async fn list_colors(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
) -> ApiResult {
    gate(&st)?;
    let _owner_id = owner(&identity)?;
    seed_color_schemas(&st).await;
    let rows = fetch_all(
        &st.pool,
        "SELECT color, version, schema_json FROM lake_color_schemas ORDER BY color, version",
        &[],
    )
    .await?;
    Ok(Json(json!({"items": rows})).into_response())
}

/// POST /api/v1/token-lake/tokens {color, payload, known_at?,
/// producer?, links?: [{to_id, rel}], supersedes?}
pub async fn create_token(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let color = body["color"]
        .as_str()
        .ok_or_else(|| err(StatusCode::BAD_REQUEST, "color is required"))?
        .to_string();
    let payload = body
        .get("payload")
        .cloned()
        .ok_or_else(|| err(StatusCode::BAD_REQUEST, "payload is required"))?;
    let producer: Producer = match body.get("producer") {
        None | Some(Value::Null) => Producer {
            kind: "api".into(),
            transition: None,
            run_id: None,
            tier_raise_by: None,
        },
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| err(StatusCode::BAD_REQUEST, format!("producer invalid: {e}")))?,
    };
    // An API caller may claim human (they are the owner curating);
    // review_transition provenance is reserved for workflow
    // execution so API writes cannot forge a review.
    if producer.kind == "review_transition" {
        return Err(err(
            StatusCode::UNPROCESSABLE_ENTITY,
            "producer.kind review_transition is reserved for workflow execution; \
             use human for owner curation",
        ));
    }
    let links = body["links"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|l| {
                    Some((
                        l["to_id"].as_str()?.to_string(),
                        l["rel"].as_str().unwrap_or("derived_from").to_string(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    let view = put_token(
        &st,
        &owner_id,
        PutRequest {
            color,
            payload,
            known_at: body["known_at"].as_str().map(str::to_string),
            producer,
            links,
            supersedes: body["supersedes"].as_str().map(str::to_string),
        },
    )
    .await?;
    Ok((StatusCode::CREATED, Json(view)).into_response())
}

/// GET /api/v1/token-lake/tokens?color=&as_of=&tier=&entity_id=&
/// include_reconstructed=&limit=
pub async fn list_tokens(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let items = query_tokens(
        &st,
        &owner_id,
        &QueryRequest {
            color: q.get("color").cloned(),
            as_of: q.get("as_of").cloned(),
            tier: q.get("tier").cloned(),
            entity_id: q.get("entity_id").cloned(),
            include_reconstructed: matches!(
                q.get("include_reconstructed").map(String::as_str),
                Some("true" | "1")
            ),
            limit: q.get("limit").and_then(|v| v.parse().ok()).unwrap_or(200),
        },
    )
    .await?;
    Ok(Json(json!({"items": items, "count": items.len()})).into_response())
}

/// GET /api/v1/token-lake/tokens/{id}
pub async fn get_token(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let row = fetch_one(
        &st.pool,
        "SELECT * FROM lake_tokens WHERE id = ? AND owner_id = ?",
        &[json!(id), json!(owner_id)],
    )
    .await?
    .ok_or_else(|| not_found("lake token"))?;
    Ok(Json(token_view(&row)).into_response())
}

/// GET /api/v1/token-lake/tokens/{id}/lineage — bounded BFS over
/// links in both directions (claim→span→source, feature→claims,
/// supersedes chains).
pub async fn token_lineage(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let root = fetch_one(
        &st.pool,
        "SELECT * FROM lake_tokens WHERE id = ? AND owner_id = ?",
        &[json!(id), json!(owner_id)],
    )
    .await?
    .ok_or_else(|| not_found("lake token"))?;
    let mut seen: Vec<Value> = vec![token_view(&root)];
    let mut seen_ids: std::collections::HashSet<String> = [id.clone()].into_iter().collect();
    let mut frontier = vec![id];
    let mut links_out: Vec<Value> = Vec::new();
    for _depth in 0..6 {
        if frontier.is_empty() || seen.len() > 200 {
            break;
        }
        let mut next = Vec::new();
        for current in &frontier {
            let links = fetch_all(
                &st.pool,
                "SELECT * FROM lake_token_links WHERE owner_id = ? \
                 AND (from_id = ? OR to_id = ?)",
                &[json!(owner_id), json!(current), json!(current)],
            )
            .await?;
            for link in links {
                let entry = json!({
                    "from_id": link["from_id"], "to_id": link["to_id"],
                    "rel": link["rel"],
                });
                if !links_out.contains(&entry) {
                    links_out.push(entry);
                }
                for other in [link["from_id"].as_str(), link["to_id"].as_str()]
                    .into_iter()
                    .flatten()
                {
                    if seen_ids.insert(other.to_string()) {
                        if let Ok(Some(row)) = fetch_one(
                            &st.pool,
                            "SELECT * FROM lake_tokens WHERE id = ? AND owner_id = ?",
                            &[json!(other), json!(owner_id)],
                        )
                        .await
                        {
                            seen.push(token_view(&row));
                            next.push(other.to_string());
                        }
                    }
                }
            }
        }
        frontier = next;
    }
    Ok(Json(json!({
        "root_id": seen[0]["id"],
        "tokens": seen,
        "links": links_out,
    }))
    .into_response())
}

/// POST /api/v1/token-lake/export {format: jsonl|csv|qlib,
/// color?, as_of?, tier_filter?, include_text?,
/// include_reconstructed?} → {manifest, content, notes[]}.
/// Qlib always exports FeatureRow tokens as the narr frame.
/// Text fields are excluded unless include_text (redaction is
/// best-effort, never proven clean; manifest says so).
pub async fn export_tokens(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let format = body["format"].as_str().unwrap_or("jsonl").to_string();
    if !["jsonl", "csv", "qlib"].contains(&format.as_str()) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "format must be jsonl, csv, or qlib (parquet not produced: \
             no parquet dependency, labelled)",
        ));
    }
    let color = if format == "qlib" {
        Some("FeatureRow".to_string())
    } else {
        body["color"].as_str().map(str::to_string)
    };
    let as_of = body["as_of"].as_str().map(str::to_string);
    let tier_filter = body["tier_filter"].as_str().map(str::to_string);
    let include_text = body["include_text"].as_bool().unwrap_or(false);
    let rows = query_tokens(
        &st,
        &owner_id,
        &QueryRequest {
            color: color.clone(),
            as_of: as_of.clone(),
            tier: tier_filter.clone(),
            entity_id: body["entity_id"].as_str().map(str::to_string),
            include_reconstructed: body["include_reconstructed"].as_bool().unwrap_or(false),
            limit: 1000,
        },
    )
    .await?;
    let (content, notes) = if format == "qlib" {
        render_qlib(&rows)
    } else {
        (
            render_export(&format, &rows, include_text)
                .map_err(|e| err(StatusCode::BAD_REQUEST, e))?,
            Vec::new(),
        )
    };
    let mut workflow_revisions: Vec<String> = rows
        .iter()
        .filter_map(|r| {
            r["payload"]["derivation"]["workflow_revision"]
                .as_str()
                .map(str::to_string)
        })
        .collect();
    workflow_revisions.sort();
    workflow_revisions.dedup();
    let manifest = ExportManifest {
        export_id: new_id(),
        format: format.clone(),
        format_label: if format == "qlib" {
            "qlib narr feature frame (CSV: datetime,instrument,$narr_*)".into()
        } else {
            format!("{format} (parquet not produced: no parquet dependency)")
        },
        color,
        as_of,
        tier_filter,
        include_text,
        redaction: if include_text {
            "text fields included at caller request; export is private \
             content, redaction not applied"
                .into()
        } else {
            "best-effort: quote/text/transcript/body/title excluded; \
             never proven clean"
                .into()
        },
        row_count: rows.len(),
        content_hash: raxor_workflow::template::sha256_hex(content.as_bytes()),
        workflow_revisions,
        created_at: now_rfc3339(),
    };
    crate::db::execute(
        &st.pool,
        "INSERT INTO lake_exports (id, owner_id, format, manifest_json, \
         content_hash, created_at) VALUES (?,?,?,?,?,?)",
        &[
            json!(manifest.export_id),
            json!(owner_id),
            json!(format),
            json!(serde_json::to_string(&manifest).unwrap_or_default()),
            json!(manifest.content_hash),
            json!(manifest.created_at),
        ],
    )
    .await?;
    Ok(Json(json!({
        "manifest": manifest,
        "content": content,
        "notes": notes,
    }))
    .into_response())
}

// ---------- workflow handler producers ----------

fn failure(message: impl Into<String>) -> HandlerFailure {
    HandlerFailure {
        error_class: "validation".into(),
        message: message.into(),
        retryable: false,
    }
}

/// `raxor.lake_put` args: {color, payload?, links?, supersedes?,
/// tier_raise_by?}. Payload defaults to the (single) input token.
/// Producer kind is review_transition only when the transition
/// contract ensures a verified tier or the transition is named
/// review — the named-transition tier-raise rule, enforced here
/// rather than trusting args.
pub(crate) async fn execute_lake_put(
    st: &AppState,
    run_id: &str,
    claim: &Claim,
) -> Result<Value, HandlerFailure> {
    let args = &claim.transition.args;
    let color = args["color"]
        .as_str()
        .ok_or_else(|| failure("raxor.lake_put needs args.color"))?
        .to_string();
    let payload = match args.get("payload") {
        Some(p) if p.is_object() => p.clone(),
        _ => claim
            .inputs
            .first()
            .map(|(_, p)| p.clone())
            .filter(|p| p.is_object())
            .ok_or_else(|| failure("raxor.lake_put needs args.payload or an object input token"))?,
    };
    let run = fetch_one(
        &st.pool,
        "SELECT owner_id FROM workflow_runs WHERE id = ?",
        &[json!(run_id)],
    )
    .await
    .map_err(|e| failure(e.to_string()))?
    .ok_or_else(|| failure("workflow run not found"))?;
    let owner_id = run["owner_id"].as_str().unwrap_or_default().to_string();
    let contract =
        crate::workflows::contract_for_claim_pub(st, run_id, &claim.transition.key).await;
    let ensures_verified = contract
        .as_ref()
        .and_then(|c| c.ensures.as_ref())
        .is_some_and(|e| {
            // Reuse the pure check via a synthetic eval shape:
            // ensures eq/in on /output/tier to a verified tier.
            let v = serde_json::to_value(e).unwrap_or(Value::Null);
            v.to_string().contains("/output/tier")
                && (v.to_string().contains("tier2_llm") || v.to_string().contains("human_verified"))
        });
    let is_review = ensures_verified || claim.transition.key.to_lowercase().contains("review");
    let links = args["links"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|l| {
                    Some((
                        l["to_id"].as_str()?.to_string(),
                        l["rel"].as_str().unwrap_or("derived_from").to_string(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    let view = put_token(
        st,
        &owner_id,
        PutRequest {
            color,
            payload,
            known_at: args["known_at"].as_str().map(str::to_string),
            producer: Producer {
                kind: if is_review {
                    "review_transition".into()
                } else {
                    "workflow_transition".into()
                },
                transition: Some(claim.transition.key.clone()),
                run_id: Some(run_id.to_string()),
                tier_raise_by: args["tier_raise_by"]
                    .as_str()
                    .map(str::to_string)
                    .or_else(|| {
                        if is_review {
                            Some(format!("transition:{}", claim.transition.key))
                        } else {
                            None
                        }
                    }),
            },
            links,
            supersedes: args["supersedes"].as_str().map(str::to_string),
        },
    )
    .await
    .map_err(|e| failure(e.1))?;
    Ok(json!({
        "token_id": view["id"],
        "color": view["color"],
        "content_hash": view["content_hash"],
        "tier": view["tier"],
        "known_at": view["known_at"],
        "_lake": {"producer_kind": view["producer"]["kind"]},
    }))
}

/// `raxor.lake_query` args: {color?, as_of?, tier?, entity_id?,
/// include_reconstructed?, limit?}. Pure; known_at<=as_of applied.
pub(crate) async fn execute_lake_query(
    st: &AppState,
    run_id: &str,
    claim: &Claim,
) -> Result<Value, HandlerFailure> {
    let args = &claim.transition.args;
    let run = fetch_one(
        &st.pool,
        "SELECT owner_id FROM workflow_runs WHERE id = ?",
        &[json!(run_id)],
    )
    .await
    .map_err(|e| failure(e.to_string()))?
    .ok_or_else(|| failure("workflow run not found"))?;
    let owner_id = run["owner_id"].as_str().unwrap_or_default().to_string();
    let tokens = query_tokens(
        st,
        &owner_id,
        &QueryRequest {
            color: args["color"].as_str().map(str::to_string),
            as_of: args["as_of"].as_str().map(str::to_string),
            tier: args["tier"].as_str().map(str::to_string),
            entity_id: args["entity_id"].as_str().map(str::to_string),
            include_reconstructed: args["include_reconstructed"].as_bool().unwrap_or(false),
            limit: args["limit"].as_i64().unwrap_or(200),
        },
    )
    .await
    .map_err(|e| failure(e.1))?;
    Ok(json!({"tokens": tokens, "count": tokens.len()}))
}
