use crate::db::{execute, fetch_all, fetch_one};
use crate::AppState;
use axum::{
    extract::{Extension, Multipart, Path, Query, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use raxor_core::{
    canonicalize_existing, hash_token, new_id, now_rfc3339, valid_scopes, validate_policy_json,
};
use serde_json::{json, Value};
use std::collections::HashMap;

pub type ApiResult = Result<Response, ApiError>;

#[derive(Debug)]
pub struct ApiError(pub StatusCode, pub String);
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error": self.1}))).into_response()
    }
}
pub fn err(code: StatusCode, msg: impl Into<String>) -> ApiError {
    ApiError(code, msg.into())
}
pub fn bad(msg: impl Into<String>) -> ApiError {
    err(StatusCode::BAD_REQUEST, msg)
}
pub fn not_found(what: &str) -> ApiError {
    err(StatusCode::NOT_FOUND, format!("{what} not found"))
}
impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        let msg = e.to_string();
        if msg.contains("UNIQUE") || msg.contains("unique") || msg.contains("duplicate") {
            err(StatusCode::CONFLICT, msg)
        } else if msg.contains("FOREIGN KEY") || msg.contains("foreign key") {
            err(StatusCode::BAD_REQUEST, msg)
        } else {
            err(StatusCode::INTERNAL_SERVER_ERROR, msg)
        }
    }
}
impl From<sqlx::Error> for ApiError {
    fn from(e: sqlx::Error) -> Self {
        // Unique/FK violations surface as 409, others 500.
        let msg = e.to_string();
        if msg.contains("UNIQUE") || msg.contains("unique") || msg.contains("duplicate") {
            err(StatusCode::CONFLICT, msg)
        } else if msg.contains("FOREIGN KEY") || msg.contains("foreign key") {
            err(StatusCode::BAD_REQUEST, msg)
        } else {
            err(StatusCode::INTERNAL_SERVER_ERROR, msg)
        }
    }
}

pub struct Entity {
    pub table: &'static str,
    pub columns: &'static [&'static str],
    pub required: &'static [&'static str],
}

pub fn entity(name: &str) -> Option<Entity> {
    Some(match name {
        "conversations" => Entity {
            table: "conversations",
            required: &[],
            columns: &[
                "id",
                "title",
                "title_source",
                "active_session_id",
                "primary_workspace_id",
                "primary_worktree_id",
                "status",
                "owner_id",
                // C1: active branch/head (BranchPicker selection).
                "active_branch_id",
                "active_head_message_id",
            ],
        },
        "sessions" => Entity {
            table: "acp_sessions",
            required: &["conversation_id"],
            columns: &[
                "id",
                "conversation_id",
                "agent_id",
                "transport",
                "protocol_revision",
                "acp_session_id",
                "status",
                "remote_endpoint",
                "cwd",
                "workspace_id",
                "branch_id",
                "forked_from_message_id",
                "seed_mode",
            ],
        },
        "runs" => Entity {
            table: "runs",
            required: &["conversation_id"],
            columns: &[
                "id",
                "conversation_id",
                "acp_session_id",
                "profile_id",
                "profile_revision",
                "workflow_id",
                "workspace_id",
                "worktree_id",
                "parent_run_id",
                "status",
                "parent_message_id",
                "branch_id",
                "edited_from_message_id",
                "branch_session_mode",
            ],
        },
        "profiles" => Entity {
            table: "profiles",
            // agent_id is conditionally required (acp executor
            // only); validate_profile enforces the executor rules.
            required: &["name"],
            columns: &[
                "id",
                "revision",
                "name",
                "description",
                "agent_id",
                "model_id",
                "instructions",
                "enabled_tools_json",
                "workflow_template_id",
                "executor_kind",
                "workflow_revision_policy",
                "workflow_template_revision_id",
                "llm_preset",
                "llm_base_url",
                "llm_model",
                "llm_api_key_secret_ref",
                "llm_temperature",
                "llm_max_tokens",
                "llm_tools_json",
                "llm_headers_json",
                "approval_policy_id",
                "icon",
                "auto_role",
                "strength",
                "workspace_policy_json",
                "status",
                "owner_id",
            ],
        },
        "approval-policies" => Entity {
            table: "approval_policies",
            required: &["name"],
            columns: &["id", "revision", "name", "rules_json"],
        },
        "workspaces" => Entity {
            table: "workspaces",
            required: &["name", "root_path"],
            columns: &[
                "id",
                "host_id",
                "name",
                "root_path",
                "vcs_kind",
                "status",
                "policy_version",
                "policy_json",
                "owner_id",
            ],
        },
        "hosts" => Entity {
            table: "execution_hosts",
            required: &["kind", "name"],
            columns: &[
                "id",
                "kind",
                "name",
                "platform",
                "endpoint_ref",
                "status",
                "owner_id",
            ],
        },
        "agents" => Entity {
            table: "agents",
            required: &["name"],
            columns: &[
                "id",
                "name",
                "transport",
                "command",
                "args_json",
                "endpoint_ref",
                "env_refs_json",
                "enabled",
                "owner_id",
            ],
        },
        "worktrees" => Entity {
            table: "workspace_worktrees",
            required: &["workspace_id", "branch"],
            columns: &[
                "id",
                "workspace_id",
                "conversation_id",
                "root_path",
                "branch",
                "base_ref",
                "base_commit",
                "status",
            ],
        },
        "approvals" => Entity {
            table: "approvals",
            required: &["capability"],
            columns: &[
                "id",
                "conversation_id",
                "session_id",
                "run_id",
                "workflow_id",
                "tool_call_id",
                "capability",
                "target_json",
                "workspace_id",
                "worktree_id",
                "status",
                "scope",
                "policy_revision",
                "expires_at",
            ],
        },
        "elicitations" => Entity {
            table: "elicitations",
            required: &["message"],
            columns: &[
                "id",
                "conversation_id",
                "session_id",
                "run_id",
                "message",
                "mode",
                "schema_json",
                "status",
                "action",
            ],
        },
        "capability-grants" => Entity {
            table: "capability_grants",
            required: &["capability"],
            columns: &[
                "id",
                "session_id",
                "conversation_id",
                "workspace_id",
                "worktree_id",
                "capability",
                "target_pattern",
                "target_path",
                "policy_revision",
                "expires_at",
                "revoked_at",
                "revoked_reason",
                "created_by",
            ],
        },
        "workflows" => Entity {
            table: "workflows",
            required: &[],
            columns: &["id", "run_id", "status", "current_revision"],
        },
        "messages" => Entity {
            table: "messages",
            required: &["conversation_id", "role"],
            columns: &[
                "id",
                "conversation_id",
                "run_id",
                "role",
                "content_json",
                "parts_json",
                "sequence",
                "parent_message_id",
                "branch_id",
                "edited_from_message_id",
                // B9: import/seed history with original timestamps;
                // bridge-written rows always stamp server time.
                "created_at",
            ],
        },
        _ => return None,
    })
}

/// Map API field aliases (camelCase / unsuffixed json) to column names.
fn normalize(entity: &Entity, body: &Value) -> Value {
    let mut out = serde_json::Map::new();
    if let Some(obj) = body.as_object() {
        for (k, v) in obj {
            let snake = camel_to_snake(k);
            let col = if entity.columns.contains(&snake.as_str()) {
                snake
            } else if entity.columns.contains(&format!("{snake}_json").as_str()) {
                format!("{snake}_json")
            } else {
                continue;
            };
            out.insert(col, v.clone());
        }
    }
    Value::Object(out)
}

fn camel_to_snake(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_uppercase() {
            out.push('_');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// D6 approval-policy rules validation: known capability keys only,
/// each allow|approval|deny. Unknown keys/values are rejected so a
/// typo in the editor (or API) cannot silently weaken a gate.
pub fn validate_approval_rules(rules: &Value) -> Result<(), ApiError> {
    let parsed;
    let rules = if let Some(text) = rules.as_str() {
        parsed = serde_json::from_str::<Value>(text).map_err(|_| bad("rules_json invalid JSON"))?;
        &parsed
    } else {
        rules
    };
    let obj = rules
        .as_object()
        .ok_or_else(|| bad("approval policy rules must be an object"))?;
    for (k, v) in obj {
        if !matches!(
            k.as_str(),
            "readOnly" | "mutating" | "shell" | "network" | "extraDir"
        ) {
            return Err(bad(format!("unknown approval rule: {k}")));
        }
        if !matches!(v.as_str(), Some("allow" | "approval" | "deny")) {
            return Err(bad(format!(
                "approval rule {k} must be allow|approval|deny"
            )));
        }
    }
    Ok(())
}

/// Profile executor validation (migrations 0017/0019), shared by
/// create and patch (patch validates the merged revision).
/// Defaults are written back into `obj` so the stored row always
/// round-trips explicit values:
/// - `executor_kind`: `acp` (default) | `workflow` | `llm`
/// - acp: `agent_id` required non-empty
/// - workflow: `workflow_template_id` required non-empty,
///   `agent_id` may be `''`; `workflow_revision_policy`
///   `latest` (default) | `pinned`, and `pinned` requires
///   `workflow_template_revision_id`.
/// - llm (direct LLM executor, docs/LLM-PROVIDERS.md):
///   `llm_base_url` + `llm_model` required, `agent_id` may be
///   `''`; `llm_preset` (when set) must be a known preset id;
///   `llm_api_key_secret_ref` is a reference (`env:NAME`/bare
///   `NAME`), never a key; `llm_temperature` 0..=2 and
///   `llm_max_tokens` a positive integer when set. The stored
///   base URL is normalized and `model_id` mirrors `llm_model`
///   so existing model-pill reads keep working.
pub fn validate_profile(obj: &mut serde_json::Map<String, Value>) -> Result<(), ApiError> {
    let text = |obj: &serde_json::Map<String, Value>, key: &str| -> Option<String> {
        obj.get(key)
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let executor = text(obj, "executor_kind").unwrap_or_else(|| "acp".to_string());
    if !matches!(executor.as_str(), "acp" | "workflow" | "llm") {
        return Err(bad("executor_kind must be acp|workflow|llm"));
    }
    let policy = text(obj, "workflow_revision_policy").unwrap_or_else(|| "latest".to_string());
    if !matches!(policy.as_str(), "latest" | "pinned") {
        return Err(bad("workflow_revision_policy must be latest|pinned"));
    }
    // LLM field shape is validated whenever present, whatever the
    // executor, so a typo cannot hide in an inactive revision.
    if let Some(preset) = text(obj, "llm_preset") {
        let known = crate::llm::presets()
            .as_array()
            .map(|items| items.iter().any(|p| p["id"] == preset.as_str()))
            .unwrap_or(false);
        if !known {
            return Err(bad(format!(
                "llm_preset must be one of omlx|mlx-lm|ollama|lm-studio|openai|generic \
                 (got {preset:?})"
            )));
        }
        obj.insert("llm_preset".into(), json!(preset));
    } else if obj.contains_key("llm_preset") {
        obj.insert("llm_preset".into(), Value::Null);
    }
    if let Some(base_url) = text(obj, "llm_base_url") {
        let normalized = crate::llm::normalize_base_url(&base_url).map_err(bad)?;
        obj.insert("llm_base_url".into(), json!(normalized));
    } else if obj.contains_key("llm_base_url") {
        obj.insert("llm_base_url".into(), Value::Null);
    }
    if let Some(model) = text(obj, "llm_model") {
        obj.insert("llm_model".into(), json!(model));
    } else if obj.contains_key("llm_model") {
        obj.insert("llm_model".into(), Value::Null);
    }
    if let Some(secret_ref) = text(obj, "llm_api_key_secret_ref") {
        crate::llm::validate_secret_ref_format(&secret_ref).map_err(bad)?;
        obj.insert("llm_api_key_secret_ref".into(), json!(secret_ref));
    } else if obj.contains_key("llm_api_key_secret_ref") {
        obj.insert("llm_api_key_secret_ref".into(), Value::Null);
    }
    if let Some(t) = obj.get("llm_temperature").filter(|v| !v.is_null()) {
        let Some(t) = t.as_f64().filter(|t| t.is_finite()) else {
            return Err(bad("llm_temperature must be a number"));
        };
        if !(0.0..=2.0).contains(&t) {
            return Err(bad("llm_temperature must be between 0 and 2"));
        }
        obj.insert("llm_temperature".into(), json!(t));
    }
    if let Some(m) = obj.get("llm_max_tokens").filter(|v| !v.is_null()) {
        let Some(m) = m.as_i64().filter(|m| *m > 0) else {
            return Err(bad("llm_max_tokens must be a positive integer"));
        };
        obj.insert("llm_max_tokens".into(), json!(m));
    }
    // Wave A tool-loop config (builtin tools / stdio MCP servers /
    // budgets): validated whenever present; MCP env values must be
    // secret refs, never plaintext. Stored as a JSON object.
    if let Some(tools) = obj.get("llm_tools_json").cloned().filter(|v| !v.is_null()) {
        crate::llm_tools::parse_tools_config(Some(&tools)).map_err(bad)?;
        let normalized = if let Some(text) = tools.as_str() {
            serde_json::from_str::<Value>(text).map_err(|_| bad("llm_tools_json invalid JSON"))?
        } else {
            tools
        };
        obj.insert("llm_tools_json".into(), normalized);
    }
    if executor == "workflow" {
        if text(obj, "workflow_template_id").is_none() {
            return Err(bad(
                "workflow_template_id is required for executor_kind=workflow",
            ));
        }
        if policy == "pinned" && text(obj, "workflow_template_revision_id").is_none() {
            return Err(bad("workflow_template_revision_id is required when \
                 workflow_revision_policy=pinned"));
        }
        // agent_id column is NOT NULL; workflow profiles store ''.
        if obj.get("agent_id").map(|v| v.is_null()).unwrap_or(true) {
            obj.insert("agent_id".into(), json!(""));
        }
    } else if executor == "llm" {
        if text(obj, "llm_base_url").is_none() {
            return Err(bad("llm_base_url is required for executor_kind=llm"));
        }
        let Some(model) = text(obj, "llm_model") else {
            return Err(bad("llm_model is required for executor_kind=llm"));
        };
        if obj.get("agent_id").map(|v| v.is_null()).unwrap_or(true) {
            obj.insert("agent_id".into(), json!(""));
        }
        obj.insert("model_id".into(), json!(model));
    } else if text(obj, "agent_id").is_none() {
        return Err(bad("agent_id is required for executor_kind=acp"));
    }
    obj.insert("executor_kind".into(), json!(executor));
    obj.insert("workflow_revision_policy".into(), json!(policy));
    Ok(())
}

pub async fn list_entity(
    State(st): State<AppState>,
    Path(name): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    let e = entity(&name).ok_or_else(|| not_found("entity"))?;
    let mut sql = format!("SELECT * FROM {}", e.table);
    let mut binds: Vec<Value> = Vec::new();
    let mut clauses = Vec::new();
    for (k, v) in &q {
        let col = camel_to_snake(k);
        if e.columns.contains(&col.as_str()) {
            clauses.push(format!("{col} = ?"));
            binds.push(Value::String(v.clone()));
        }
    }
    if !clauses.is_empty() {
        sql.push_str(&format!(" WHERE {}", clauses.join(" AND ")));
    }
    if e.table == "profiles" || e.table == "approval_policies" {
        sql.push_str(" ORDER BY id, revision DESC");
    } else if e.columns.contains(&"id") {
        sql.push_str(" ORDER BY created_at DESC");
    }
    sql.push_str(" LIMIT 500");
    let rows = fetch_all(&st.pool, &sql, &binds).await?;
    // For versioned entities, list only latest revision per id unless ?all=1.
    let rows =
        if (e.table == "profiles" || e.table == "approval_policies") && !q.contains_key("all") {
            let mut seen = std::collections::HashSet::new();
            rows.into_iter()
                .filter(|r| seen.insert(r["id"].as_str().unwrap_or("").to_string()))
                .collect()
        } else {
            rows
        };
    Ok(Json(json!({ "items": rows })).into_response())
}

/// Summary-first history parts (LI 2026-12-29: reloading a long
/// chat was still slow — the latest page shipped every folded
/// tool result / reasoning body in full, then the browser parsed
/// and partly mounted it behind a closed drawer). In
/// `parts=summary` mode the page keeps only what the folded
/// surface renders: visible text, group counts (part types),
/// tool titles/chips/status, the latest reasoning snippet and
/// small data notes. Heavy bodies are stubbed (`_rx_stub`) and
/// fetched on expand from
/// GET /conversations/{id}/messages/{message_id}/parts.
fn summarize_part(part: &Value) -> Value {
    let Some(obj) = part.as_object() else {
        return part.clone();
    };
    let mut out = obj.clone();
    match obj.get("type").and_then(Value::as_str) {
        Some("reasoning") => {
            if let Some(text) = obj.get("text").and_then(Value::as_str) {
                if text.chars().count() > 240 {
                    let snippet: String = text.chars().skip(text.chars().count() - 240).collect();
                    out.insert("text".into(), json!(snippet));
                    out.insert("_rx_stub".into(), json!(true));
                    out.insert("_rx_full_chars".into(), json!(text.chars().count()));
                }
            }
        }
        Some("tool-call") => {
            let had_result = out.remove("result").is_some();
            let had_args_text = out.remove("argsText").is_some();
            if let Some(args) = obj.get("args").and_then(Value::as_object) {
                let mut slim = serde_json::Map::new();
                for k in ["kind", "title", "status"] {
                    if let Some(v) = args.get(k) {
                        slim.insert(k.into(), v.clone());
                    }
                }
                if let Some(input) = args.get("input").and_then(Value::as_object) {
                    let mut slim_input = serde_json::Map::new();
                    for k in ["command", "path", "query", "url", "file"] {
                        if let Some(v) = input.get(k).and_then(Value::as_str) {
                            slim_input
                                .insert(k.into(), json!(v.chars().take(200).collect::<String>()));
                        }
                    }
                    if !slim_input.is_empty() {
                        slim.insert("input".into(), Value::Object(slim_input));
                    }
                }
                if let Some(loc) = args
                    .get("locations")
                    .and_then(Value::as_array)
                    .and_then(|a| a.first())
                    .and_then(|l| l.get("path"))
                    .and_then(Value::as_str)
                {
                    slim.insert(
                        "locations".into(),
                        json!([{ "path": loc.chars().take(200).collect::<String>() }]),
                    );
                }
                out.insert("args".into(), Value::Object(slim));
            } else {
                out.remove("args");
            }
            if had_result || had_args_text {
                out.insert("_rx_stub".into(), json!(true));
            }
        }
        Some("data") => {
            let name = obj.get("name").and_then(Value::as_str).unwrap_or("");
            if name == "raxor.compaction" {
                if let Some(data) = out.get_mut("data").and_then(Value::as_object_mut) {
                    if data.remove("summary").is_some() {
                        data.insert("_rx_stub".into(), json!(true));
                    }
                }
            } else if !matches!(
                name,
                "raxor.generative" | "raxor.artifact" | "raxor.sources"
            ) && part.to_string().len() > 8192
            {
                out.insert("data".into(), json!({ "_rx_stub": true }));
            }
        }
        _ => {}
    }
    Value::Object(out)
}

fn summarize_history_row(row: &mut Value) {
    let Some(obj) = row.as_object_mut() else {
        return;
    };
    // row_to_json expands *_json columns into values.
    let parts = match obj.get("parts_json") {
        Some(Value::Array(parts)) => Some(parts.clone()),
        Some(Value::String(raw)) => serde_json::from_str::<Vec<Value>>(raw).ok(),
        _ => None,
    };
    if let Some(parts) = parts {
        if !parts.is_empty() {
            // Visible text rides in parts; content_json.text is a
            // duplicate copy the summary surface never reads.
            obj.insert("content_json".into(), json!({ "text": "" }));
        }
        obj.insert(
            "parts_json".into(),
            Value::Array(parts.iter().map(summarize_part).collect()),
        );
        obj.insert("parts_summary".into(), json!(true));
    }
}

/// GET /api/v1/conversations/{id}/messages/{message_id}/parts
///
/// Full persisted parts for one message — the expand-time fetch
/// behind summary-first history. 404 when the message is not in
/// the conversation (live runtime ids simply miss).
pub async fn conversation_message_parts(
    State(st): State<AppState>,
    Path((id, message_id)): Path<(String, String)>,
) -> ApiResult {
    let row = fetch_one(
        &st.pool,
        "SELECT id, conversation_id, role, content_json, parts_json \
         FROM messages WHERE conversation_id = ? AND id = ?",
        &[json!(id), json!(message_id)],
    )
    .await?;
    match row {
        Some(row) => Ok(Json(row).into_response()),
        None => Err(not_found("message")),
    }
}

/// GET /api/v1/conversations/{id}/messages?limit=30&before=<cursor>
///
/// Server-paginated chat history (LI 2026-12-28: lazy loading is
/// mandatory — reloading a long chat froze the browser when the
/// whole history, parts_json included, rendered at once). The
/// first page is the LATEST `limit` messages; pass the returned
/// `page.next_before` cursor back as `before` to walk older pages
/// (scroll-up). Items are chronological (oldest first) within the
/// page. The cursor is opaque: sequence|created_at|id of the
/// oldest row in the page, so duplicate sequences (imports/seeds)
/// cannot skip or repeat rows. `before_sequence=<n>` is accepted
/// as a simpler cursor for API callers. The generic
/// GET /api/v1/messages list is unchanged for on-demand consumers
/// (Petri projection, workflow conversion scope) that genuinely
/// need the full history; the chat surface must not use it.
pub async fn conversation_messages(
    State(st): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    let conv = fetch_one(
        &st.pool,
        "SELECT id FROM conversations WHERE id = ?",
        &[json!(id.clone())],
    )
    .await?;
    if conv.is_none() {
        return Err(not_found("conversation"));
    }
    let limit: i64 = match q.get("limit") {
        Some(v) => v
            .parse::<i64>()
            .map_err(|_| bad("limit must be an integer"))?
            .clamp(1, 200),
        None => 30,
    };
    // parts=summary: folded-surface stubs, full bodies on expand
    // (see summarize_part). Default stays full for API callers.
    let summary_parts = match q.get("parts").map(String::as_str) {
        None | Some("full") => false,
        Some("summary") => true,
        Some(_) => return Err(bad("parts must be summary or full")),
    };
    // Byte budget on top of the message-count limit: one huge
    // assistant turn must not blow the page. Newest rows win;
    // at least 6 rows always ship so the chat never opens empty.
    let max_bytes: usize = match q.get("max_bytes") {
        Some(v) => v
            .parse::<usize>()
            .map_err(|_| bad("max_bytes must be an integer"))?
            .clamp(65_536, 8 * 1024 * 1024),
        None => 1024 * 1024,
    };
    // Cursor: (sequence, created_at, id) strictly-older tuple.
    let cursor: Option<(i64, String, String)> = if let Some(raw) = q.get("before") {
        let mut parts = raw.splitn(3, '|');
        let seq = parts
            .next()
            .and_then(|s| s.parse::<i64>().ok())
            .ok_or_else(|| bad("before cursor is malformed"))?;
        let created = parts.next().unwrap_or("").to_string();
        let mid = parts.next().unwrap_or("").to_string();
        Some((seq, created, mid))
    } else if let Some(raw) = q.get("before_sequence") {
        let seq = raw
            .parse::<i64>()
            .map_err(|_| bad("before_sequence must be an integer"))?;
        // Empty created_at/id sort before every real row at the
        // same sequence, so this means sequence < seq exactly.
        Some((seq, String::new(), String::new()))
    } else {
        None
    };
    let total_row = fetch_one(
        &st.pool,
        "SELECT COUNT(*) AS n FROM messages WHERE conversation_id = ?",
        &[json!(id.clone())],
    )
    .await?;
    let total = total_row
        .as_ref()
        .and_then(|r| r["n"].as_i64())
        .unwrap_or(0);
    // Run timing/branch mode ride the page (LEFT JOIN) so the
    // chat never fetches the whole /runs list before first paint
    // just to render elapsed-time chips.
    let select = "SELECT m.*, r.started_at AS run_started_at, \
        r.completed_at AS run_completed_at, \
        r.branch_session_mode AS run_branch_session_mode \
        FROM messages m LEFT JOIN runs r ON r.id = m.run_id";
    let (sql, binds): (String, Vec<Value>) = match &cursor {
        Some((seq, created, mid)) => (
            format!(
                "{select} WHERE m.conversation_id = ? AND (\
                   m.sequence < ? \
                   OR (m.sequence = ? AND m.created_at < ?) \
                   OR (m.sequence = ? AND m.created_at = ? AND m.id < ?)) \
                 ORDER BY m.sequence DESC, m.created_at DESC, m.id DESC LIMIT ?"
            ),
            vec![
                json!(id.clone()),
                json!(seq),
                json!(seq),
                json!(created),
                json!(seq),
                json!(created),
                json!(mid),
                json!(limit + 1),
            ],
        ),
        None => (
            format!(
                "{select} WHERE m.conversation_id = ? \
                 ORDER BY m.sequence DESC, m.created_at DESC, m.id DESC LIMIT ?"
            ),
            vec![json!(id.clone()), json!(limit + 1)],
        ),
    };
    let mut rows = fetch_all(&st.pool, &sql, &binds).await?;
    let mut has_more = rows.len() as i64 > limit;
    if has_more {
        rows.truncate(limit as usize);
    }
    if summary_parts {
        for row in &mut rows {
            summarize_history_row(row);
        }
    }
    // Byte budget: rows are newest-first here; keep from the
    // newest until the budget fills (minimum 6), drop the older
    // tail of the page and report has_more so scroll-up walks it.
    {
        let mut used = 0usize;
        let mut keep = rows.len();
        for (i, row) in rows.iter().enumerate() {
            used += row.to_string().len();
            if i >= 6 && used > max_bytes {
                keep = i;
                break;
            }
        }
        if keep < rows.len() {
            rows.truncate(keep);
            has_more = true;
        }
    }
    let next_before = if has_more {
        rows.last().map(|r| {
            format!(
                "{}|{}|{}",
                r["sequence"].as_i64().unwrap_or(0),
                r["created_at"].as_str().unwrap_or(""),
                r["id"].as_str().unwrap_or("")
            )
        })
    } else {
        None
    };
    rows.reverse(); // chronological within the page
    Ok(Json(json!({
        "items": rows,
        "page": {
            "limit": limit,
            "has_more": has_more,
            "next_before": next_before,
            "total": total,
        },
    }))
    .into_response())
}

pub async fn get_entity(
    State(st): State<AppState>,
    Path((name, id)): Path<(String, String)>,
) -> ApiResult {
    let e = entity(&name).ok_or_else(|| not_found("entity"))?;
    let sql = if e.table == "profiles" || e.table == "approval_policies" {
        format!(
            "SELECT * FROM {} WHERE id = ? ORDER BY revision DESC LIMIT 1",
            e.table
        )
    } else {
        format!("SELECT * FROM {} WHERE id = ?", e.table)
    };
    let row = fetch_one(&st.pool, &sql, &[Value::String(id)]).await?;
    match row {
        Some(r) => Ok(Json(r).into_response()),
        None => Err(not_found(&name)),
    }
}

pub async fn create_entity(
    State(st): State<AppState>,
    Path(name): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    let e = entity(&name).ok_or_else(|| not_found("entity"))?;
    let mut data = normalize(&e, &body);
    let obj = data.as_object_mut().unwrap();
    for req in e.required {
        if obj.get(*req).is_none() || obj.get(*req) == Some(&Value::Null) {
            return Err(bad(format!("{req} is required")));
        }
    }
    // Entity-specific validation / defaults.
    match name.as_str() {
        "workspaces" => {
            let root = obj["root_path"]
                .as_str()
                .ok_or_else(|| bad("root_path must be a string"))?;
            let canon = canonicalize_existing(root).map_err(|e| bad(e.to_string()))?;
            if !canon.is_dir() {
                return Err(bad("root_path must be a directory"));
            }
            let vcs = if canon.join(".git").exists() {
                "git"
            } else {
                "none"
            };
            obj.insert("root_path".into(), json!(canon.to_string_lossy()));
            obj.entry("host_id".to_string()).or_insert(json!("local"));
            obj.entry("vcs_kind".to_string()).or_insert(json!(vcs));
            if let Some(p) = obj.get("policy_json").cloned() {
                let pv = if p.is_string() {
                    serde_json::from_str(p.as_str().unwrap())
                        .map_err(|_| bad("policy_json invalid JSON"))?
                } else {
                    p
                };
                validate_policy_json(&pv).map_err(bad)?;
                obj.insert("policy_json".into(), pv);
            }
        }
        "conversations" => {
            // A3: a title supplied at creation is the user's.
            if obj
                .get("title")
                .and_then(|v| v.as_str())
                .map(|t| !t.is_empty())
                .unwrap_or(false)
            {
                obj.entry("title_source".to_string())
                    .or_insert(json!("user"));
            }
            if let Some(ws) = obj.get("primary_workspace_id").and_then(|v| v.as_str()) {
                let row = fetch_one(
                    &st.pool,
                    "SELECT status FROM workspaces WHERE id = ?",
                    &[json!(ws)],
                )
                .await?;
                match row {
                    None => return Err(bad("primary_workspace_id not found")),
                    Some(r) if r["status"] == "archived" => {
                        return Err(bad("workspace is archived"));
                    }
                    _ => {}
                }
            }
        }
        "profiles" | "approval-policies" => {
            if name == "approval-policies" {
                if let Some(rules) = obj.get("rules_json") {
                    validate_approval_rules(rules)?;
                }
            }
            if name == "profiles"
                && obj
                    .get("name")
                    .and_then(|v| v.as_str())
                    .map(|n| n.trim().is_empty())
                    .unwrap_or(false)
            {
                return Err(bad("profile name must not be empty"));
            }
            if name == "profiles" {
                validate_profile(obj)?;
            }
            let id = obj
                .get("id")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(new_id);
            let next: i64 = sqlx::query_scalar(&crate::db::translate(
                &st.pool,
                &format!(
                    "SELECT COALESCE(MAX(revision),0)+1 FROM {} WHERE id = ?",
                    e.table
                ),
            ))
            .bind(&id)
            .fetch_one(&st.pool)
            .await
            .unwrap_or(1);
            obj.insert("id".into(), json!(id));
            obj.insert("revision".into(), json!(next));
        }
        "capability-grants" => {
            obj.entry("created_by".to_string()).or_insert(json!("api"));
        }
        _ => {}
    }
    let row = insert_row(&st, &e, data).await?;
    Ok((StatusCode::CREATED, Json(row)).into_response())
}

pub async fn insert_row(st: &AppState, e: &Entity, data: Value) -> Result<Value, ApiError> {
    let mut obj = data.as_object().cloned().unwrap_or_default();
    let now = now_rfc3339();
    if e.table != "profiles" && e.table != "approval_policies" {
        obj.entry("id".to_string())
            .or_insert_with(|| json!(new_id()));
    }
    // created_at/updated_at exist on most tables; messages/approvals/grants
    // have created_at only, workflows both, tokens handled elsewhere.
    let has_created = !matches!(e.table, "run_snapshots");
    let has_updated = matches!(
        e.table,
        "conversations"
            | "acp_sessions"
            | "runs"
            | "profiles"
            | "workspaces"
            | "execution_hosts"
            | "agents"
            | "workspace_worktrees"
            | "workflows"
            | "artifacts"
    );
    if has_created {
        obj.entry("created_at".to_string())
            .or_insert(json!(now.clone()));
    }
    if has_updated {
        obj.entry("updated_at".to_string()).or_insert(json!(now));
    }
    let cols: Vec<String> = obj.keys().cloned().collect();
    let placeholders = cols.iter().map(|_| "?").collect::<Vec<_>>().join(",");
    let sql = format!(
        "INSERT INTO {} ({}) VALUES ({})",
        e.table,
        cols.join(","),
        placeholders
    );
    let binds: Vec<Value> = cols.iter().map(|c| obj[c].clone()).collect();
    execute(&st.pool, &sql, &binds).await?;
    let id = obj["id"].as_str().unwrap_or("").to_string();
    let row = fetch_one(
        &st.pool,
        &format!(
            "SELECT * FROM {} WHERE id = ? ORDER BY {} DESC LIMIT 1",
            e.table,
            if e.table == "profiles" || e.table == "approval_policies" {
                "revision"
            } else {
                "created_at"
            }
        ),
        &[json!(id)],
    )
    .await?;
    Ok(row.unwrap_or(Value::Object(obj)))
}

pub async fn patch_entity(
    State(st): State<AppState>,
    Path((name, id)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> ApiResult {
    let e = entity(&name).ok_or_else(|| not_found("entity"))?;
    if e.table == "profiles" || e.table == "approval_policies" {
        // Patch = new revision copying current row.
        let cur = fetch_one(
            &st.pool,
            &format!(
                "SELECT * FROM {} WHERE id = ? ORDER BY revision DESC LIMIT 1",
                e.table
            ),
            &[json!(id.clone())],
        )
        .await?
        .ok_or_else(|| not_found(&name))?;
        let mut merged = cur.as_object().cloned().unwrap_or_default();
        merged.remove("created_at");
        merged.remove("updated_at");
        if let Some(patch) = normalize(&e, &body).as_object() {
            for (k, v) in patch {
                if k != "id" && k != "revision" {
                    merged.insert(k.clone(), v.clone());
                }
            }
        }
        if e.table == "approval_policies" {
            if let Some(rules) = merged.get("rules_json") {
                validate_approval_rules(rules)?;
            }
        }
        if e.table == "profiles"
            && merged
                .get("name")
                .and_then(|v| v.as_str())
                .map(|n| n.trim().is_empty())
                .unwrap_or(false)
        {
            return Err(bad("profile name must not be empty"));
        }
        if e.table == "profiles" {
            validate_profile(&mut merged)?;
        }
        let next = cur["revision"].as_i64().unwrap_or(1) + 1;
        merged.insert("revision".into(), json!(next));
        let row = insert_row(&st, &e, Value::Object(merged)).await?;
        return Ok(Json(row).into_response());
    }
    let data = normalize(&e, &body);
    let mut obj = data.as_object().cloned().unwrap_or_default();
    // A3 user-title-wins: a REST rename marks the title user-owned so
    // later agent session_info titles cannot clobber it. Clearing the
    // title hands ownership back (agent may fill it again).
    // Branch head must be a persisted message in this conversation:
    // a client optimistic id stored here matches no row and reload
    // silently falls back to the newest branch.
    if e.table == "conversations" {
        if let Some(head) = obj
            .get("active_head_message_id")
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty())
        {
            let row = fetch_one(
                &st.pool,
                "SELECT id FROM messages WHERE id = ? AND conversation_id = ?",
                &[json!(head), json!(id.clone())],
            )
            .await?;
            if row.is_none() {
                return Err(bad(
                    "active_head_message_id is not a message in this conversation",
                ));
            }
        }
    }
    if e.table == "conversations" && obj.contains_key("title") {
        let user_owned = obj["title"]
            .as_str()
            .map(|t| !t.trim().is_empty())
            .unwrap_or(false);
        obj.insert(
            "title_source".into(),
            if user_owned {
                json!("user")
            } else {
                Value::Null
            },
        );
    }
    let mut sets = Vec::new();
    let mut binds = Vec::new();
    for (k, v) in &obj {
        if k == "id" {
            continue;
        }
        sets.push(format!("{k} = ?"));
        binds.push(v.clone());
    }
    if sets.is_empty() {
        return Err(bad("no updatable fields"));
    }
    if matches!(
        e.table,
        "conversations"
            | "acp_sessions"
            | "runs"
            | "workspaces"
            | "execution_hosts"
            | "agents"
            | "workspace_worktrees"
            | "workflows"
    ) {
        sets.push("updated_at = ?".into());
        binds.push(json!(now_rfc3339()));
    }
    binds.push(json!(id.clone()));
    let n = execute(
        &st.pool,
        &format!("UPDATE {} SET {} WHERE id = ?", e.table, sets.join(",")),
        &binds,
    )
    .await?;
    if n == 0 {
        return Err(not_found(&name));
    }
    let row = fetch_one(
        &st.pool,
        &format!("SELECT * FROM {} WHERE id = ?", e.table),
        &[json!(id)],
    )
    .await?;
    if e.table == "conversations"
        && (obj.contains_key("primary_workspace_id") || obj.contains_key("primary_worktree_id"))
    {
        // Workspace rebind changes the ACP cwd: supersede live sessions
        // so the next run/seed starts in the new root, not the old one.
        crate::bridge::invalidate_conversation_sessions(&st, &id).await;
    }
    Ok(Json(row.unwrap_or(json!({}))).into_response())
}

pub async fn archive_restore(
    State(st): State<AppState>,
    Path((name, id, action)): Path<(String, String, String)>,
) -> ApiResult {
    let e = entity(&name).ok_or_else(|| not_found("entity"))?;
    let archive = action == "archive";
    if !archive && action != "restore" {
        return Err(not_found("action"));
    }
    let now = now_rfc3339();
    let (status, archived_at): (&str, Value) = if archive {
        ("archived", json!(now))
    } else {
        ("active", Value::Null)
    };
    // Runs/sessions restore to a neutral status.
    let status = if !archive && e.table == "runs" {
        "completed"
    } else if !archive && e.table == "acp_sessions" {
        "closed"
    } else {
        status
    };
    let has_archived_at = matches!(
        e.table,
        "conversations" | "acp_sessions" | "runs" | "workspaces"
    );
    let sql = if has_archived_at {
        format!(
            "UPDATE {} SET status = ?, archived_at = ? WHERE id = ?",
            e.table
        )
    } else {
        format!("UPDATE {} SET status = ? WHERE id = ?", e.table)
    };
    let binds = if has_archived_at {
        vec![json!(status), archived_at, json!(id.clone())]
    } else {
        vec![json!(status), json!(id.clone())]
    };
    let n = execute(&st.pool, &sql, &binds).await?;
    if n == 0 {
        return Err(not_found(&name));
    }
    let row = fetch_one(
        &st.pool,
        &format!("SELECT * FROM {} WHERE id = ?", e.table),
        &[json!(id)],
    )
    .await?;
    Ok(Json(row.unwrap_or(json!({}))).into_response())
}

pub async fn list_sessions(State(st): State<AppState>, Path(conv_id): Path<String>) -> ApiResult {
    let rows = fetch_all(
        &st.pool,
        "SELECT * FROM acp_sessions WHERE conversation_id = ? ORDER BY created_at DESC",
        &[json!(conv_id)],
    )
    .await?;
    Ok(Json(json!({"items": rows})).into_response())
}

pub async fn create_session(
    State(st): State<AppState>,
    Path(conv_id): Path<String>,
    Json(mut body): Json<Value>,
) -> ApiResult {
    if let Some(o) = body.as_object_mut() {
        o.insert("conversation_id".into(), json!(conv_id));
        o.entry("agent_id".to_string()).or_insert(json!("fake"));
    }
    create_entity(State(st), Path("sessions".into()), Json(body)).await
}

pub async fn profile_revisions(State(st): State<AppState>, Path(id): Path<String>) -> ApiResult {
    let rows = fetch_all(
        &st.pool,
        "SELECT * FROM profiles WHERE id = ? ORDER BY revision DESC",
        &[json!(id)],
    )
    .await?;
    Ok(Json(json!({"items": rows})).into_response())
}

pub async fn run_events(
    State(st): State<AppState>,
    Path(run_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    let after: i64 = q
        .get("after")
        .and_then(|s| crate::bridge::parse_cursor(s))
        .unwrap_or(0);
    let rows = fetch_all(
        &st.pool,
        "SELECT * FROM workflow_events WHERE run_id = ? AND sequence > ? ORDER BY sequence",
        &[json!(run_id), json!(after)],
    )
    .await?;
    Ok(Json(json!({"items": rows})).into_response())
}

pub async fn workflow_snapshot(State(st): State<AppState>, Path(id): Path<String>) -> ApiResult {
    let wf = fetch_one(
        &st.pool,
        "SELECT * FROM workflows WHERE id = ?",
        &[json!(id.clone())],
    )
    .await?
    .ok_or_else(|| not_found("workflow"))?;
    let rev = fetch_one(
        &st.pool,
        "SELECT * FROM workflow_revisions WHERE workflow_id = ? ORDER BY revision DESC LIMIT 1",
        &[json!(id)],
    )
    .await?;
    let (places, transitions, tokens) = if let Some(r) = &rev {
        let rid = r["id"].clone();
        (
            fetch_all(
                &st.pool,
                "SELECT * FROM workflow_places WHERE workflow_revision_id = ?",
                std::slice::from_ref(&rid),
            )
            .await?,
            fetch_all(
                &st.pool,
                "SELECT * FROM workflow_transitions WHERE workflow_revision_id = ?",
                std::slice::from_ref(&rid),
            )
            .await?,
            fetch_all(
                &st.pool,
                "SELECT * FROM workflow_tokens WHERE workflow_revision_id = ?",
                &[rid],
            )
            .await?,
        )
    } else {
        (vec![], vec![], vec![])
    };
    // Enabled transitions + marking computed from graph_json + tokens
    // (goflow /transitions/enabled + /marking parity).
    let (enabled, marking) = compute_enabled(&rev, &places, &tokens);
    Ok(
        Json(json!({"workflow": wf, "revision": rev, "places": places,
        "transitions": transitions, "tokens": tokens,
        "enabled_transitions": enabled, "marking": marking}))
        .into_response(),
    )
}

fn compute_enabled(
    rev: &Option<Value>,
    places: &[Value],
    tokens: &[Value],
) -> (Vec<String>, Value) {
    let Some(graph) = rev
        .as_ref()
        .and_then(|r| r["graph_json"].as_str())
        .and_then(|g| serde_json::from_str::<raxor_workflow::WorkflowNet>(g).ok())
    else {
        return (vec![], json!({}));
    };
    let place_key: std::collections::HashMap<String, String> = places
        .iter()
        .filter_map(|p| {
            Some((
                p["id"].as_str()?.to_string(),
                p["place_key"].as_str()?.to_string(),
            ))
        })
        .collect();
    let mut state = raxor_workflow::WorkflowState::new(graph);
    let mut marking = serde_json::Map::new();
    for t in tokens {
        let key = t["place_id"]
            .as_str()
            .and_then(|id| place_key.get(id).cloned())
            .unwrap_or_default();
        let status = match t["state"].as_str().unwrap_or("active") {
            "waiting" => raxor_workflow::TokenStatus::Waiting,
            "done" => raxor_workflow::TokenStatus::Done,
            "failed" => raxor_workflow::TokenStatus::Failed,
            "cancelled" => raxor_workflow::TokenStatus::Cancelled,
            _ => raxor_workflow::TokenStatus::Active,
        };
        if let Some(a) = marking
            .entry(key.clone())
            .or_insert_with(|| json!([]))
            .as_array_mut()
        {
            a.push(json!({
                "id": t["token_key"], "state": t["state"],
                "payload": t["provenance_json"],
                "created_at": t["created_at"], "updated_at": t["updated_at"],
            }));
        }
        state.tokens.push(raxor_workflow::Token {
            id: t["token_key"].as_str().unwrap_or("main").into(),
            place_id: key,
            status,
            payload: t["provenance_json"].clone(),
            created_at: t["created_at"].as_str().map(str::to_string),
            updated_at: t["updated_at"].as_str().map(str::to_string),
            ..Default::default()
        });
    }
    (state.enabled_transitions(), Value::Object(marking))
}

/// Approval decision — REST is authoritative and idempotent.
pub async fn approval_decision(
    State(st): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    let decision = body["decision"]
        .as_str()
        .ok_or_else(|| bad("decision required"))?;
    if !matches!(decision, "allow_once" | "always_allow" | "deny") {
        return Err(bad("decision must be allow_once|always_allow|deny"));
    }
    let approval = fetch_one(
        &st.pool,
        "SELECT * FROM approvals WHERE id = ?",
        &[json!(id.clone())],
    )
    .await?
    .ok_or_else(|| not_found("approval"))?;
    if approval["status"] != "pending" {
        // Idempotent replay of the same decision; conflict otherwise.
        let existing = approval["scope"].as_str().unwrap_or("");
        if existing == decision {
            return Ok(Json(approval).into_response());
        }
        return Err(err(StatusCode::CONFLICT, "approval already decided"));
    }
    if let Some(exp) = approval["expires_at"].as_str() {
        if exp < now_rfc3339().as_str() {
            execute(
                &st.pool,
                "UPDATE approvals SET status='expired' WHERE id=?",
                &[json!(id)],
            )
            .await?;
            return Err(err(StatusCode::GONE, "approval expired"));
        }
    }
    // Scoped Always Allow (LI 2026-12-27): the decision body may
    // carry grant_scope exact|directory|workspace|capability and
    // an optional grant_pattern (shell prefix like "npm run *",
    // or a directory pattern like /path/to/dir/*). Resolve and
    // validate BEFORE marking the approval decided, so a bad
    // scope is a 400 that leaves the approval pending instead of
    // a decided approval with a silently wrong grant. Defaults:
    // read=workspace, write=directory, shell=command-prefix,
    // capability for path-less capabilities (bridge::
    // default_grant_scope). grantScope/grantPattern camelCase
    // aliases are accepted for UI convenience.
    let body_str = |keys: &[&str]| -> Result<Option<String>, ApiError> {
        for key in keys {
            match body.get(*key) {
                None | Some(Value::Null) => continue,
                Some(Value::String(s)) => return Ok(Some(s.clone())),
                Some(_) => return Err(bad(format!("{key} must be a string"))),
            }
        }
        Ok(None)
    };
    let requested_scope = body_str(&["grant_scope", "grantScope"])?;
    let requested_pattern = body_str(&["grant_pattern", "grantPattern"])?;
    let requested_expiry = body_str(&["grant_expiry", "grantExpiry"])?;
    if let Some(scope) = requested_scope.as_deref() {
        if !crate::bridge::GRANT_SCOPES.contains(&scope.trim()) {
            return Err(bad(format!(
                "grant_scope must be exact|directory|workspace|capability, got {scope:?}"
            )));
        }
    }
    if let Some(expiry) = requested_expiry.as_deref() {
        if !crate::bridge::GRANT_EXPIRIES.contains(&expiry.trim()) {
            return Err(bad(format!(
                "grant_expiry must be session|workspace|none, got {expiry:?}"
            )));
        }
    }
    let capability = approval["capability"]
        .as_str()
        .unwrap_or("tool")
        .to_string();
    let target_json = &approval["target_json"];
    let grant_root = match target_json
        .get("grantRoot")
        .and_then(|v| v.as_str())
        .filter(|r| !r.is_empty())
        .map(str::to_string)
    {
        Some(root) => Some(root),
        None => crate::llm_tools::bound_root(
            &st,
            approval["workspace_id"].as_str(),
            approval["worktree_id"].as_str(),
        )
        .await
        .map(|r| r.to_string_lossy().to_string()),
    };
    let target_path = target_json
        .get("path")
        .and_then(|v| v.as_str())
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .or_else(|| crate::bridge::extract_target_path(&target_json["toolCall"]));
    let command = target_json
        .get("command")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(str::to_string)
        .or_else(|| crate::bridge::extract_command(&target_json["toolCall"]));
    let resolved = if decision == "always_allow" {
        Some(
            crate::bridge::resolve_grant_scope(
                &capability,
                target_path.as_deref(),
                grant_root.as_deref(),
                command.as_deref(),
                requested_scope.as_deref(),
                requested_pattern.as_deref(),
                requested_expiry.as_deref(),
                approval["workspace_id"]
                    .as_str()
                    .is_some_and(|w| !w.is_empty()),
                approval["session_id"]
                    .as_str()
                    .is_some_and(|v| !v.is_empty())
                    || approval["conversation_id"]
                        .as_str()
                        .is_some_and(|v| !v.is_empty()),
            )
            .map_err(bad)?,
        )
    } else {
        None
    };
    let status = if decision == "deny" {
        "denied"
    } else {
        "approved"
    };
    let now = now_rfc3339();
    execute(&st.pool,
        "UPDATE approvals SET status=?, scope=?, decided_at=?, decided_by=? WHERE id=? AND status='pending'",
        &[json!(status), json!(decision), json!(now), json!(body["decided_by"].as_str().unwrap_or("api")), json!(id.clone())]).await?;
    if let Some(resolved) = resolved {
        // Record the granted scope on the approval itself too
        // (creators that did not label it at request time still
        // leave an honest record for the UI/audit), including
        // scopeOptions for approvals created before they existed.
        if let Some(target) = approval["target_json"].as_object() {
            let mut target = target.clone();
            target.entry("scopeOptions".to_string()).or_insert_with(|| {
                crate::bridge::grant_scope_options(
                    &capability,
                    target_path.as_deref(),
                    grant_root.as_deref(),
                    command.as_deref(),
                )
            });
            target.insert("grantScope".into(), json!(resolved.label));
            target.insert("grant_scope".into(), json!(resolved.scope));
            target.insert("grant_expiry".into(), json!(resolved.expiry));
            target.insert("grantExpiry".into(), json!(resolved.expiry));
            target.insert(
                "grantPattern".into(),
                resolved
                    .pattern
                    .clone()
                    .map(|p| json!(p))
                    .unwrap_or(Value::Null),
            );
            target.insert(
                "grantRoot".into(),
                grant_root.clone().map(|r| json!(r)).unwrap_or(Value::Null),
            );
            let _ = execute(
                &st.pool,
                "UPDATE approvals SET target_json=? WHERE id=?",
                &[json!(Value::Object(target).to_string()), json!(id.clone())],
            )
            .await;
        }
        // target_pattern carries scope:<scope>@<expiry>[:<shell pattern>],
        // target_path the exact file / directory / workspace
        // root (NULL = capability-wide); see bridge grant docs.
        // Lifetime binding: session grants drop the workspace
        // binding (they die with the conversation/session),
        // workspace grants drop the session/conversation
        // binding (they survive into other conversations in
        // the workspace), none keeps both. Lookup enforces the
        // same rule from the encoded expiry (bridge).
        let (session_id, conversation_id, workspace_id, worktree_id) = match resolved.expiry {
            "session" => (
                approval["session_id"].clone(),
                approval["conversation_id"].clone(),
                Value::Null,
                Value::Null,
            ),
            "workspace"
                if approval["workspace_id"]
                    .as_str()
                    .is_some_and(|w| !w.is_empty()) =>
            {
                (
                    Value::Null,
                    Value::Null,
                    approval["workspace_id"].clone(),
                    approval["worktree_id"].clone(),
                )
            }
            _ => (
                approval["session_id"].clone(),
                approval["conversation_id"].clone(),
                approval["workspace_id"].clone(),
                approval["worktree_id"].clone(),
            ),
        };
        let grant = json!({
            "id": new_id(),
            "session_id": session_id,
            "conversation_id": conversation_id,
            "workspace_id": workspace_id,
            "worktree_id": worktree_id,
            "capability": approval["capability"],
            "target_pattern": resolved.target_pattern,
            "target_path": resolved.target_path.map(|p| json!(p)).unwrap_or(Value::Null),
            "policy_revision": approval["policy_revision"],
            "created_by": body["decided_by"].as_str().unwrap_or("api"),
        });
        let e = entity("capability-grants").unwrap();
        insert_row(&st, &e, grant).await?;
    }
    let row = fetch_one(
        &st.pool,
        "SELECT * FROM approvals WHERE id = ?",
        &[json!(id)],
    )
    .await?;
    // Pilot: a workflow gate decision resumes the waiting attempt
    // (live driver polls; after restart the respawned worker
    // reconciles the decided gate). Spawn is deduped per run.
    if let Some(wfr) = row
        .as_ref()
        .and_then(|r| r["workflow_run_id"].as_str().map(|s| s.to_string()))
    {
        crate::workflows::spawn_workflow_worker(st.clone(), wfr);
    }
    // R1: decision is persisted above (server-authoritative);
    // resume_gate only wakes the parked executor driver.
    let _ = st
        .acp_executor
        .resume_gate_by_id(raxor_execution::GateDecision {
            gate_id: id.clone(),
            outcome: if decision == "deny" {
                raxor_execution::GateOutcome::Denied
            } else {
                raxor_execution::GateOutcome::Approved
            },
            decided_by: body["decided_by"].as_str().unwrap_or("api").to_string(),
            payload: json!({"scope": decision}),
        });
    Ok(Json(row.unwrap_or(json!({}))).into_response())
}

/// Elicitation answer — REST is authoritative and idempotent, like
/// approvals. Body: {action: accept|decline|cancel, content?: object}.
pub async fn elicitation_answer(
    State(st): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    let action = body["action"]
        .as_str()
        .ok_or_else(|| bad("action required"))?;
    if !matches!(action, "accept" | "decline" | "cancel") {
        return Err(bad("action must be accept|decline|cancel"));
    }
    let row = fetch_one(
        &st.pool,
        "SELECT * FROM elicitations WHERE id = ?",
        &[json!(id.clone())],
    )
    .await?
    .ok_or_else(|| not_found("elicitation"))?;
    if row["status"] != "pending" {
        if row["action"].as_str() == Some(action) {
            return Ok(Json(row).into_response());
        }
        return Err(err(StatusCode::CONFLICT, "elicitation already answered"));
    }
    let now = now_rfc3339();
    execute(&st.pool,
        "UPDATE elicitations SET status='answered', action=?, answer_json=?, answered_at=? WHERE id=? AND status='pending'",
        &[json!(action),
          json!(body.get("content").cloned().unwrap_or(json!({})).to_string()),
          json!(now), json!(id.clone())]).await?;
    let row = fetch_one(
        &st.pool,
        "SELECT * FROM elicitations WHERE id = ?",
        &[json!(id)],
    )
    .await?;
    if let Some(wfr) = row
        .as_ref()
        .and_then(|r| r["workflow_run_id"].as_str().map(|s| s.to_string()))
    {
        crate::workflows::spawn_workflow_worker(st.clone(), wfr);
    }
    // R1: answer persisted above; wake the parked driver.
    let _ = st
        .acp_executor
        .resume_gate_by_id(raxor_execution::GateDecision {
            gate_id: id.clone(),
            outcome: if action == "accept" {
                raxor_execution::GateOutcome::Answered
            } else {
                raxor_execution::GateOutcome::Denied
            },
            decided_by: body["decided_by"]
                .as_str()
                .unwrap_or("operator")
                .to_string(),
            payload: json!({"action": action}),
        });
    Ok(Json(row.unwrap_or(json!({}))).into_response())
}

pub async fn create_worktree(
    State(st): State<AppState>,
    Path(ws_id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    let ws = fetch_one(
        &st.pool,
        "SELECT * FROM workspaces WHERE id = ?",
        &[json!(ws_id.clone())],
    )
    .await?
    .ok_or_else(|| not_found("workspace"))?;
    let branch = body["branch"]
        .as_str()
        .ok_or_else(|| bad("branch required"))?
        .to_string();
    let base_ref = body["base_ref"]
        .as_str()
        .or(body["baseRef"].as_str())
        .unwrap_or("HEAD")
        .to_string();
    let wt_id = new_id();
    let root = st.cfg.lake_dir.join("worktrees").join(&ws_id).join(&wt_id);
    std::fs::create_dir_all(root.parent().unwrap())
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut base_commit: Option<String> = None;
    if ws["vcs_kind"] == "git" {
        let out = std::process::Command::new("git")
            .args([
                "-C",
                ws["root_path"].as_str().unwrap_or(""),
                "worktree",
                "add",
                "-b",
                &branch,
                root.to_str().unwrap_or(""),
                &base_ref,
            ])
            .output()
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        if !out.status.success() {
            return Err(bad(format!(
                "git worktree add failed: {}",
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        let rev = std::process::Command::new("git")
            .args(["-C", root.to_str().unwrap_or(""), "rev-parse", "HEAD"])
            .output()
            .ok();
        if let Some(rev) = rev {
            base_commit = Some(String::from_utf8_lossy(&rev.stdout).trim().to_string());
        }
    } else {
        std::fs::create_dir_all(&root)
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }
    let canon =
        canonicalize_existing(root.to_str().unwrap_or("")).map_err(|e| bad(e.to_string()))?;
    let e = entity("worktrees").unwrap();
    let row = insert_row(
        &st,
        &e,
        json!({
            "id": wt_id, "workspace_id": ws_id,
            "conversation_id": body["conversation_id"].clone(),
            "root_path": canon.to_string_lossy(), "branch": branch,
            "base_ref": base_ref, "base_commit": base_commit, "status": "active",
        }),
    )
    .await?;
    // Bind conversation if given.
    if let Some(conv) = body["conversation_id"].as_str() {
        execute(&st.pool,
            "UPDATE conversations SET primary_workspace_id=?, primary_worktree_id=?, updated_at=? WHERE id=?",
            &[json!(ws_id), json!(wt_id), json!(now_rfc3339()), json!(conv)]).await?;
        crate::bridge::invalidate_conversation_sessions(&st, conv).await;
    }
    Ok((StatusCode::CREATED, Json(row)).into_response())
}

// ---- API keys (admin) ----
pub async fn list_api_keys(State(st): State<AppState>) -> ApiResult {
    let rows = fetch_all(&st.pool,
        "SELECT id,name,scopes_json,expires_at,revoked_at,last_used_at,created_at FROM api_keys ORDER BY created_at DESC",
        &[]).await?;
    Ok(Json(json!({"items": rows})).into_response())
}

pub async fn create_api_key(State(st): State<AppState>, Json(body): Json<Value>) -> ApiResult {
    let scopes: Vec<String> = body["scopes"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_else(|| vec!["read".into()]);
    if !valid_scopes(&scopes) {
        return Err(bad("invalid scopes"));
    }
    let token = format!(
        "rx_{}{}",
        new_id().replace('-', ""),
        new_id().replace('-', "")
    );
    let id = new_id();
    execute(&st.pool,
        "INSERT INTO api_keys (id,name,token_hash,scopes_json,expires_at,created_at) VALUES (?,?,?,?,?,?)",
        &[json!(id), json!(body["name"].as_str().unwrap_or("key")), json!(hash_token(&token)),
          json!(serde_json::to_string(&scopes).unwrap()), body["expires_at"].clone(), json!(now_rfc3339())]).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({"id": id, "token": token, "scopes": scopes,
        "note": "token shown once; only its hash is stored"})),
    )
        .into_response())
}

pub async fn delete_api_key(State(st): State<AppState>, Path(id): Path<String>) -> ApiResult {
    let n = execute(
        &st.pool,
        "UPDATE api_keys SET revoked_at=? WHERE id=? AND revoked_at IS NULL",
        &[json!(now_rfc3339()), json!(id)],
    )
    .await?;
    if n == 0 {
        return Err(not_found("api key"));
    }
    Ok(Json(json!({"revoked": true})).into_response())
}

// ---- Artifacts (lake-backed) ----
fn sanitize_filename(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect::<String>()
        .trim_start_matches('.')
        .to_string()
}

pub async fn upload_artifact(State(st): State<AppState>, mut mp: Multipart) -> ApiResult {
    let mut file_bytes: Option<Vec<u8>> = None;
    let mut filename = "artifact.bin".to_string();
    let mut mime = "application/octet-stream".to_string();
    let mut fields: HashMap<String, String> = HashMap::new();
    while let Some(field) = mp.next_field().await.map_err(|e| bad(e.to_string()))? {
        let name = field.name().unwrap_or("").to_string();
        if name == "file" {
            filename = sanitize_filename(field.file_name().unwrap_or("artifact.bin"));
            if filename.is_empty() {
                filename = "artifact.bin".into();
            }
            mime = field
                .content_type()
                .unwrap_or("application/octet-stream")
                .to_string();
            file_bytes = Some(
                field
                    .bytes()
                    .await
                    .map_err(|e| bad(e.to_string()))?
                    .to_vec(),
            );
        } else {
            fields.insert(name, field.text().await.unwrap_or_default());
        }
    }
    let bytes = file_bytes.ok_or_else(|| bad("multipart field 'file' required"))?;
    if bytes.len() > st.cfg.max_artifact_bytes {
        return Err(err(StatusCode::PAYLOAD_TOO_LARGE, "artifact too large"));
    }
    let id = new_id();
    let conv = fields
        .get("conversation_id")
        .cloned()
        .unwrap_or_else(|| "_".into());
    let run = fields.get("run_id").cloned().unwrap_or_else(|| "_".into());
    for part in [&conv, &run] {
        if part.contains('/') || part.contains("..") {
            return Err(bad("invalid id"));
        }
    }
    let storage_key = format!("conversations/{conv}/runs/{run}/artifacts/{id}/{filename}");
    let dest = st.cfg.lake_dir.join(&storage_key);
    std::fs::create_dir_all(dest.parent().unwrap())
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    // Atomic write via temp + rename.
    let tmp = dest.with_extension("tmp");
    std::fs::write(&tmp, &bytes)
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    std::fs::rename(&tmp, &dest)
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let now = now_rfc3339();
    execute(&st.pool,
        "INSERT INTO artifacts (id,conversation_id,session_id,run_id,workflow_id,name,storage_key,content_hash,mime_type,byte_size,metadata_json,created_at,updated_at) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)",
        &[json!(id), fields.get("conversation_id").map(|s| json!(s)).unwrap_or(Value::Null),
          fields.get("session_id").map(|s| json!(s)).unwrap_or(Value::Null),
          fields.get("run_id").map(|s| json!(s)).unwrap_or(Value::Null),
          fields.get("workflow_id").map(|s| json!(s)).unwrap_or(Value::Null),
          json!(fields.get("name").cloned().unwrap_or(filename)), json!(storage_key),
          json!(raxor_core::sha256_hex(&bytes)), json!(mime), json!(bytes.len() as i64),
          json!("{}"), json!(now), json!(now)]).await?;
    let row = fetch_one(
        &st.pool,
        "SELECT * FROM artifacts WHERE id = ?",
        &[json!(id)],
    )
    .await?;
    Ok((StatusCode::CREATED, Json(row.unwrap_or(json!({})))).into_response())
}

pub async fn list_artifacts(
    State(st): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    let mut sql = "SELECT * FROM artifacts WHERE deleted_at IS NULL".to_string();
    let mut binds = Vec::new();
    for col in ["conversation_id", "run_id", "session_id"] {
        if let Some(v) = q.get(col) {
            sql.push_str(&format!(" AND {col} = ?"));
            binds.push(json!(v));
        }
    }
    sql.push_str(" ORDER BY created_at DESC LIMIT 500");
    let rows = fetch_all(&st.pool, &sql, &binds).await?;
    Ok(Json(json!({"items": rows})).into_response())
}

async fn artifact_row(st: &AppState, id: &str) -> Result<Value, ApiError> {
    fetch_one(
        &st.pool,
        "SELECT * FROM artifacts WHERE id = ? AND deleted_at IS NULL",
        &[json!(id)],
    )
    .await?
    .ok_or_else(|| not_found("artifact"))
}

pub async fn get_artifact(State(st): State<AppState>, Path(id): Path<String>) -> ApiResult {
    Ok(Json(artifact_row(&st, &id).await?).into_response())
}

/// Parse a single HTTP Range (bytes=a-b | a- | -n) against len.
pub fn parse_range(header: &str, len: u64) -> Option<(u64, u64)> {
    let spec = header.strip_prefix("bytes=")?.split(',').next()?.trim();
    let (a, b) = spec.split_once('-')?;
    if len == 0 {
        return None;
    }
    if a.is_empty() {
        let n: u64 = b.parse().ok()?;
        if n == 0 {
            return None;
        }
        return Some((len.saturating_sub(n), len - 1));
    }
    let start: u64 = a.parse().ok()?;
    if start >= len {
        return None;
    }
    let end = if b.is_empty() {
        len - 1
    } else {
        b.parse::<u64>().ok()?.min(len - 1)
    };
    (end >= start).then_some((start, end))
}

/// List zip central-directory entries (names/sizes only; never
/// extracts, so no zip-slip surface). Cap 500 entries.
pub fn zip_entries(bytes: &[u8]) -> Vec<Value> {
    let mut out = Vec::new();
    // Find End Of Central Directory (PK\x05\x06) from the tail.
    let tail_start = bytes.len().saturating_sub(65_557);
    let mut eocd = None;
    for i in (tail_start..bytes.len().saturating_sub(21)).rev() {
        if &bytes[i..i + 4] == b"PK\x05\x06" {
            eocd = Some(i);
            break;
        }
    }
    let Some(eocd) = eocd else { return out };
    let count = u16::from_le_bytes([bytes[eocd + 10], bytes[eocd + 11]]) as usize;
    let mut off = u32::from_le_bytes([
        bytes[eocd + 16],
        bytes[eocd + 17],
        bytes[eocd + 18],
        bytes[eocd + 19],
    ]) as usize;
    for _ in 0..count.min(500) {
        if off + 46 > bytes.len() || &bytes[off..off + 4] != b"PK\x01\x02" {
            break;
        }
        let u32_at =
            |o: usize| u32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]);
        let u16_at = |o: usize| u16::from_le_bytes([bytes[o], bytes[o + 1]]) as usize;
        let compressed = u32_at(off + 20);
        let size = u32_at(off + 24);
        let name_len = u16_at(off + 28);
        let extra_len = u16_at(off + 30);
        let comment_len = u16_at(off + 32);
        let name_start = off + 46;
        let name_end = (name_start + name_len).min(bytes.len());
        out.push(json!({
            "name": String::from_utf8_lossy(&bytes[name_start..name_end]),
            "size": size, "compressedSize": compressed,
        }));
        off = name_end + extra_len + comment_len;
    }
    out
}

pub async fn artifact_entries(State(st): State<AppState>, Path(id): Path<String>) -> ApiResult {
    let row = artifact_row(&st, &id).await?;
    let key = row["storage_key"].as_str().unwrap_or("");
    let path = raxor_core::resolve_within(&st.cfg.lake_dir, key).map_err(|e| bad(e.to_string()))?;
    let bytes = std::fs::read(&path).map_err(|_| not_found("artifact payload"))?;
    if !bytes.starts_with(b"PK\x03\x04") {
        return Err(bad("artifact is not a zip archive"));
    }
    Ok(Json(json!({ "items": zip_entries(&bytes) })).into_response())
}

pub async fn download_artifact(
    State(st): State<AppState>,
    Path(id): Path<String>,
    headers: axum::http::HeaderMap,
) -> ApiResult {
    let row = artifact_row(&st, &id).await?;
    let key = row["storage_key"].as_str().unwrap_or("");
    // storage_key is server-generated; still verify containment under lake.
    let path = raxor_core::resolve_within(&st.cfg.lake_dir, key).map_err(|e| bad(e.to_string()))?;
    let mime = row["mime_type"]
        .as_str()
        .unwrap_or("application/octet-stream")
        .to_string();
    let len = std::fs::metadata(&path)
        .map_err(|_| not_found("artifact payload"))?
        .len();
    // Range support for media seeking (video/audio players).
    if let Some(range) = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| parse_range(v, len))
    {
        use std::io::{Read, Seek, SeekFrom};
        let (start, end) = range;
        let mut file = std::fs::File::open(&path).map_err(|_| not_found("artifact payload"))?;
        file.seek(SeekFrom::Start(start))
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let mut bytes = Vec::with_capacity((end - start + 1) as usize);
        file.take(end - start + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        return Ok((
            StatusCode::PARTIAL_CONTENT,
            [
                (header::CONTENT_TYPE, mime),
                (header::ACCEPT_RANGES, "bytes".to_string()),
                (header::CONTENT_RANGE, format!("bytes {start}-{end}/{len}")),
            ],
            bytes,
        )
            .into_response());
    }
    let bytes = std::fs::read(&path).map_err(|_| not_found("artifact payload"))?;
    Ok((
        [
            (header::CONTENT_TYPE, mime),
            (header::ACCEPT_RANGES, "bytes".to_string()),
        ],
        bytes,
    )
        .into_response())
}

pub async fn patch_artifact(
    State(st): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    artifact_row(&st, &id).await?;
    let mut sets = Vec::new();
    let mut binds = Vec::new();
    if let Some(n) = body["name"].as_str() {
        sets.push("name = ?".to_string());
        binds.push(json!(n));
    }
    if !body["metadata"].is_null() {
        sets.push("metadata_json = ?".to_string());
        binds.push(json!(body["metadata"].to_string()));
    }
    if sets.is_empty() {
        return Err(bad("nothing to update"));
    }
    sets.push("updated_at = ?".into());
    binds.push(json!(now_rfc3339()));
    binds.push(json!(id.clone()));
    execute(
        &st.pool,
        &format!("UPDATE artifacts SET {} WHERE id = ?", sets.join(",")),
        &binds,
    )
    .await?;
    Ok(Json(artifact_row(&st, &id).await?).into_response())
}

pub async fn delete_artifact(State(st): State<AppState>, Path(id): Path<String>) -> ApiResult {
    let row = artifact_row(&st, &id).await?;
    execute(
        &st.pool,
        "UPDATE artifacts SET deleted_at = ? WHERE id = ?",
        &[json!(now_rfc3339()), json!(id)],
    )
    .await?;
    if let Ok(path) =
        raxor_core::resolve_within(&st.cfg.lake_dir, row["storage_key"].as_str().unwrap_or(""))
    {
        let _ = std::fs::remove_file(path);
    }
    Ok(Json(json!({"deleted": true})).into_response())
}

// ---------- Wave D3: scheduler/effects/leases ops (ADR §12) ----------

fn query_filter(q: &HashMap<String, String>, allowed: &[&str]) -> (Vec<String>, Vec<Value>) {
    let mut clauses = Vec::new();
    let mut binds = Vec::new();
    for col in allowed {
        if let Some(v) = q.get(*col) {
            clauses.push(format!("{col} = ?"));
            binds.push(json!(v));
        }
    }
    (clauses, binds)
}

pub async fn list_effects(
    State(st): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    let (clauses, binds) = query_filter(&q, &["status", "run_id", "transition_id"]);
    let mut sql = "SELECT * FROM workflow_effects".to_string();
    if !clauses.is_empty() {
        sql.push_str(&format!(" WHERE {}", clauses.join(" AND ")));
    }
    sql.push_str(" ORDER BY created_at DESC LIMIT 500");
    let rows = fetch_all(&st.pool, &sql, &binds).await?;
    Ok(Json(json!({ "items": rows })).into_response())
}

/// Record an effect intent/outcome. Idempotent on idempotency_key:
/// replay returns the existing row, never a duplicate effect.
pub async fn create_effect(State(st): State<AppState>, Json(body): Json<Value>) -> ApiResult {
    let key = body["idempotency_key"]
        .as_str()
        .filter(|k| !k.is_empty())
        .ok_or_else(|| bad("idempotency_key required"))?;
    if let Some(existing) = fetch_one(
        &st.pool,
        "SELECT * FROM workflow_effects WHERE idempotency_key = ?",
        &[json!(key)],
    )
    .await?
    {
        return Ok(Json(existing).into_response());
    }
    let status = body["status"].as_str().unwrap_or("intent");
    if !matches!(status, "intent" | "unknown" | "succeeded" | "failed") {
        return Err(bad("status must be intent|unknown|succeeded|failed"));
    }
    let id = new_id();
    let now = now_rfc3339();
    execute(
        &st.pool,
        "INSERT INTO workflow_effects (id,idempotency_key,run_id,token_id,transition_id,attempt,status,intent_json,result_json,provider_correlation_id,lease_owner,started_at,created_at) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)",
        &[
            json!(id),
            json!(key),
            body["run_id"].clone(),
            body["token_id"].clone(),
            body["transition_id"].clone(),
            json!(body["attempt"].as_i64().unwrap_or(1)),
            json!(status),
            json!(body
                .get("intent")
                .map(|v| v.to_string())
                .unwrap_or_else(|| "{}".into())),
            body.get("result").map(|v| json!(v.to_string())).unwrap_or(Value::Null),
            body["provider_correlation_id"].clone(),
            body["lease_owner"].clone(),
            json!(now.clone()),
            json!(now),
        ],
    )
    .await?;
    let row = fetch_one(
        &st.pool,
        "SELECT * FROM workflow_effects WHERE id = ?",
        &[json!(id)],
    )
    .await?;
    Ok((StatusCode::CREATED, Json(row.unwrap_or(json!({})))).into_response())
}

/// Operator resolution of an `unknown` effect (ADR §12: ambiguous
/// effects never silently become success). Exactly once: the
/// conditional UPDATE wins once; later attempts are rejected (409)
/// and audited. Replay with the accepted idempotency_key returns
/// the original outcome without a second audit row.
pub async fn resolve_effect(
    State(st): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    let resolution = body["resolution"]
        .as_str()
        .ok_or_else(|| bad("resolution required"))?;
    if !matches!(resolution, "succeeded" | "failed") {
        return Err(bad("resolution must be succeeded|failed"));
    }
    let effect = fetch_one(
        &st.pool,
        "SELECT * FROM workflow_effects WHERE id = ?",
        &[json!(id.clone())],
    )
    .await?
    .ok_or_else(|| not_found("workflow effect"))?;
    let idem = body["idempotency_key"].as_str().map(|s| s.to_string());
    if let Some(key) = &idem {
        let prior = fetch_one(
            &st.pool,
            "SELECT * FROM workflow_effect_resolutions WHERE effect_id = ? AND idempotency_key = ? AND outcome = 'accepted'",
            &[json!(id.clone()), json!(key)],
        )
        .await?;
        if let Some(prior) = prior {
            if prior["resolution"].as_str() == Some(resolution) {
                return Ok(Json(effect).into_response());
            }
            return Err(err(
                StatusCode::CONFLICT,
                "idempotency_key already used for a different resolution",
            ));
        }
    }
    let now = now_rfc3339();
    let decided_by = body["decided_by"].as_str().unwrap_or("operator");
    let n = execute(
        &st.pool,
        "UPDATE workflow_effects SET status=?, resolved_at=?, resolved_by=?, resolution_note=?, completed_at=? WHERE id=? AND status='unknown'",
        &[
            json!(resolution),
            json!(now.clone()),
            json!(decided_by),
            body["note"].clone(),
            json!(now.clone()),
            json!(id.clone()),
        ],
    )
    .await?;
    let outcome = if n == 1 { "accepted" } else { "rejected" };
    execute(
        &st.pool,
        "INSERT INTO workflow_effect_resolutions (id,effect_id,resolution,outcome,note,decided_by,idempotency_key,created_at) VALUES (?,?,?,?,?,?,?,?)",
        &[
            json!(new_id()),
            json!(id.clone()),
            json!(resolution),
            json!(outcome),
            body["note"].clone(),
            json!(decided_by),
            idem.map(|k| json!(k)).unwrap_or(Value::Null),
            json!(now),
        ],
    )
    .await?;
    if n == 0 {
        return Err(err(
            StatusCode::CONFLICT,
            format!(
                "effect is not unknown (status={}); resolution rejected and audited",
                effect["status"].as_str().unwrap_or("?")
            ),
        ));
    }
    let row = fetch_one(
        &st.pool,
        "SELECT * FROM workflow_effects WHERE id = ?",
        &[json!(id)],
    )
    .await?;
    Ok(Json(row.unwrap_or(json!({}))).into_response())
}

pub async fn list_effect_resolutions(
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult {
    let rows = fetch_all(
        &st.pool,
        "SELECT * FROM workflow_effect_resolutions WHERE effect_id = ? ORDER BY created_at",
        &[json!(id)],
    )
    .await?;
    Ok(Json(json!({ "items": rows })).into_response())
}

pub async fn list_leases(
    State(st): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    let (clauses, binds) = query_filter(&q, &["status", "owner_id", "token_id", "transition_id"]);
    let mut sql = "SELECT * FROM workflow_leases".to_string();
    if !clauses.is_empty() {
        sql.push_str(&format!(" WHERE {}", clauses.join(" AND ")));
    }
    sql.push_str(" ORDER BY created_at DESC LIMIT 500");
    let rows = fetch_all(&st.pool, &sql, &binds).await?;
    Ok(Json(json!({ "items": rows })).into_response())
}

/// Claim a lease. An active unexpired lease for the same
/// token+transition held by another owner conflicts; an expired
/// lease is reclaimed with a bumped fencing epoch.
pub async fn create_lease(State(st): State<AppState>, Json(body): Json<Value>) -> ApiResult {
    for req in ["token_id", "transition_id", "owner_id", "lease_expires_at"] {
        if body[req].as_str().filter(|v| !v.is_empty()).is_none() {
            return Err(bad(format!("{req} required")));
        }
    }
    let now = now_rfc3339();
    let existing = fetch_all(
        &st.pool,
        "SELECT * FROM workflow_leases WHERE token_id = ? AND transition_id = ? AND status = 'active' ORDER BY fencing_epoch DESC",
        &[body["token_id"].clone(), body["transition_id"].clone()],
    )
    .await?;
    let mut fencing = body["fencing_epoch"].as_i64().unwrap_or(1);
    for lease in &existing {
        let expires = lease["lease_expires_at"].as_str().unwrap_or("");
        if expires > now.as_str() && lease["owner_id"] != body["owner_id"] {
            return Err(err(
                StatusCode::CONFLICT,
                "active lease held by another owner",
            ));
        }
        if expires <= now.as_str() {
            execute(
                &st.pool,
                "UPDATE workflow_leases SET status='expired' WHERE id = ?",
                &[lease["id"].clone()],
            )
            .await?;
            fencing = fencing.max(lease["fencing_epoch"].as_i64().unwrap_or(1) + 1);
        }
    }
    let id = new_id();
    execute(
        &st.pool,
        "INSERT INTO workflow_leases (id,token_id,transition_id,owner_id,status,lease_expires_at,heartbeat_at,attempt,fencing_epoch,created_at) VALUES (?,?,?,?,'active',?,?,?,?,?)",
        &[
            json!(id),
            body["token_id"].clone(),
            body["transition_id"].clone(),
            body["owner_id"].clone(),
            body["lease_expires_at"].clone(),
            json!(now.clone()),
            json!(body["attempt"].as_i64().unwrap_or(1)),
            json!(fencing),
            json!(now),
        ],
    )
    .await?;
    let row = fetch_one(
        &st.pool,
        "SELECT * FROM workflow_leases WHERE id = ?",
        &[json!(id)],
    )
    .await?;
    Ok((StatusCode::CREATED, Json(row.unwrap_or(json!({})))).into_response())
}

pub async fn release_lease(
    State(st): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    let owner = body["owner_id"]
        .as_str()
        .ok_or_else(|| bad("owner_id required"))?;
    let n = execute(
        &st.pool,
        "UPDATE workflow_leases SET status='released' WHERE id = ? AND owner_id = ? AND status = 'active'",
        &[json!(id.clone()), json!(owner)],
    )
    .await?;
    if n == 0 {
        return Err(err(
            StatusCode::CONFLICT,
            "lease not active or not owned by owner_id",
        ));
    }
    let row = fetch_one(
        &st.pool,
        "SELECT * FROM workflow_leases WHERE id = ?",
        &[json!(id)],
    )
    .await?;
    Ok(Json(row.unwrap_or(json!({}))).into_response())
}

pub async fn health(State(st): State<AppState>) -> Response {
    Json(json!({"status": "ok", "service": "raxor-server",
                "workflows_enabled": st.cfg.workflows_enabled}))
    .into_response()
}

/// Authenticated storage locations (LI 2026-12-27: "where is the
/// profile configuration stored?"). Profiles live in the
/// `profiles` table of the server database — SQLite file under
/// RAXOR_LAKE_DIR by default, Postgres when DATABASE_URL is set
/// (credentials never echoed, only the kind).
pub async fn server_info(State(st): State<AppState>) -> Response {
    let (database_kind, database_path) =
        if let Some(path) = st.cfg.database_url.strip_prefix("sqlite://") {
            ("sqlite", Some(path.to_string()))
        } else if st.cfg.is_postgres() {
            ("postgres", None)
        } else {
            ("unknown", None)
        };
    Json(json!({
        "lake_dir": st.cfg.lake_dir.to_string_lossy(),
        "database_kind": database_kind,
        "database_path": database_path,
        "profile_storage": "profiles table in the server database \
            (edit via Agent dialog; saving creates a new revision)",
        "workflows_enabled": st.cfg.workflows_enabled,
    }))
    .into_response()
}

/// Detached background processes started by the bash tool
/// (dev servers/watchers). Kill only accepts registry pids.
pub async fn list_background_processes() -> Response {
    let items: Vec<Value> = crate::llm_tools::list_background_processes()
        .into_iter()
        .map(|p| {
            json!({"pid": p.pid, "command": p.command,
            "log_path": p.log_path, "url": p.url})
        })
        .collect();
    Json(json!({"items": items})).into_response()
}

pub async fn kill_background_process(Path(pid): Path<u32>) -> ApiResult {
    if crate::llm_tools::kill_background_process(pid) {
        Ok(Json(json!({"pid": pid, "killed": true})).into_response())
    } else {
        Err(err(
            StatusCode::NOT_FOUND,
            "no such background process (only bash-tool detached pids can be stopped)",
        ))
    }
}

pub async fn readiness(State(st): State<AppState>) -> ApiResult {
    sqlx::query("SELECT 1").execute(&st.pool).await?;
    Ok(Json(json!({"status": "ready"})).into_response())
}

pub async fn openapi() -> Response {
    Json(crate::openapi::document()).into_response()
}

/// POST /api/v1/messages/{id}/feedback {type: positive|negative, comment?}
/// Backs assistant-ui's FeedbackAdapter. One row per (message, caller);
/// re-submitting updates it. Message need not exist yet (client ids for
/// in-flight messages), conversation_id is resolved when it does.
pub async fn message_feedback(
    State(st): State<AppState>,
    Path(message_id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    let kind = body["type"].as_str().unwrap_or("");
    if !matches!(kind, "positive" | "negative") {
        return Err(bad("type must be positive or negative"));
    }
    let msg = fetch_one(
        &st.pool,
        "SELECT * FROM messages WHERE id=?",
        &[json!(message_id.clone())],
    )
    .await?;
    let conv = msg
        .as_ref()
        .map(|m| m["conversation_id"].clone())
        .unwrap_or_else(|| body["conversation_id"].clone());
    let caller = body["created_by"].as_str().unwrap_or("api").to_string();
    execute(&st.pool,
        "INSERT INTO message_feedback (id,message_id,conversation_id,type,comment,created_by,created_at) \
         VALUES (?,?,?,?,?,?,?) ON CONFLICT(message_id,created_by) \
         DO UPDATE SET type=excluded.type, comment=excluded.comment, created_at=excluded.created_at",
        &[json!(new_id()), json!(message_id.clone()), conv, json!(kind),
          body["comment"].clone(), json!(caller), json!(now_rfc3339())]).await?;
    let row = fetch_one(
        &st.pool,
        "SELECT * FROM message_feedback WHERE message_id=? AND created_by=?",
        &[json!(message_id), json!(caller)],
    )
    .await?;
    Ok(Json(row.unwrap_or(json!({}))).into_response())
}

/// GET /api/v1/workspaces/{id}/files?path=<rel>&limit=<n>
/// Contained directory listing for @-mention completion (ADR §8: every
/// workspace operation checked against the authorized root).
pub async fn workspace_files(
    State(st): State<AppState>,
    Path(ws_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    let ws = fetch_one(
        &st.pool,
        "SELECT * FROM workspaces WHERE id=?",
        &[json!(ws_id)],
    )
    .await?
    .ok_or_else(|| not_found("workspace"))?;
    let root = canonicalize_existing(ws["root_path"].as_str().unwrap_or(""))
        .map_err(|e| bad(e.to_string()))?;
    let rel = q.get("path").cloned().unwrap_or_default();
    let dir = if rel.is_empty() {
        root.clone()
    } else {
        raxor_core::resolve_within(&root, &rel).map_err(|e| bad(e.to_string()))?
    };
    let limit: usize = q
        .get("limit")
        .and_then(|v| v.parse().ok())
        .unwrap_or(200)
        .min(1000);
    let mut items = Vec::new();
    let mut stack = vec![dir];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for entry in rd.flatten() {
            if items.len() >= limit {
                break;
            }
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || name == "node_modules" || name == "target" {
                continue;
            }
            let Ok(canon) = path.canonicalize() else {
                continue;
            };
            if !canon.starts_with(&root) {
                continue;
            } // symlink escape
            let is_dir = canon.is_dir();
            let rel_path = canon
                .strip_prefix(&root)
                .unwrap_or(&canon)
                .to_string_lossy()
                .to_string();
            items.push(
                json!({"path": rel_path, "name": name, "kind": if is_dir {"dir"} else {"file"}}),
            );
            if is_dir {
                stack.push(canon);
            }
        }
        if items.len() >= limit {
            break;
        }
    }
    items.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    Ok(Json(json!({"items": items})).into_response())
}

/// GET /api/v1/workspaces/{id}/tree?path=<rel>
/// One-level listing for the Explorer card (lazy expand).
/// Dotfiles shown except .git; symlink escapes excluded.
pub async fn workspace_tree(
    State(st): State<AppState>,
    Path(ws_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    let ws = fetch_one(
        &st.pool,
        "SELECT * FROM workspaces WHERE id=?",
        &[json!(ws_id)],
    )
    .await?
    .ok_or_else(|| not_found("workspace"))?;
    let root = canonicalize_existing(ws["root_path"].as_str().unwrap_or(""))
        .map_err(|e| bad(e.to_string()))?;
    let rel = q.get("path").cloned().unwrap_or_default();
    let dir = if rel.is_empty() {
        root.clone()
    } else {
        raxor_core::resolve_within(&root, &rel).map_err(|e| bad(e.to_string()))?
    };
    let mut items = Vec::new();
    let rd = std::fs::read_dir(&dir).map_err(|e| bad(e.to_string()))?;
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name == ".git" {
            continue;
        }
        let path = entry.path();
        let Ok(canon) = path.canonicalize() else {
            continue;
        };
        if !canon.starts_with(&root) {
            continue;
        }
        let is_dir = canon.is_dir();
        let size = if is_dir {
            Value::Null
        } else {
            json!(std::fs::metadata(&canon).map(|m| m.len()).unwrap_or(0))
        };
        items.push(json!({
            "name": name,
            "path": canon.strip_prefix(&root).unwrap_or(&canon)
                .to_string_lossy(),
            "kind": if is_dir { "dir" } else { "file" },
            "size": size,
            "is_submodule": is_dir && path.join(".git").is_file(),
            "is_repo": is_dir && path.join(".git").exists(),
        }));
        if items.len() >= 1000 {
            break;
        }
    }
    items.sort_by(|a, b| {
        let ka = if a["kind"] == "dir" { 0 } else { 1 };
        let kb = if b["kind"] == "dir" { 0 } else { 1 };
        ka.cmp(&kb)
            .then(a["name"].as_str().cmp(&b["name"].as_str()))
    });
    Ok(Json(json!({ "path": rel, "items": items })).into_response())
}

async fn git_out(dir: &std::path::Path, args: &[&str]) -> Option<String> {
    let out = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        tokio::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_TERMINAL_PROMPT", "0")
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).to_string())
}

/// GET /api/v1/workspaces/{id}/git-detail?path=<repo rel>
/// Branches, recent history, submodules and nested repos for
/// the Source Control card. Changes come from git-status.
pub async fn workspace_git_detail(
    State(st): State<AppState>,
    Path(ws_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    let ws = fetch_one(
        &st.pool,
        "SELECT * FROM workspaces WHERE id=?",
        &[json!(ws_id)],
    )
    .await?
    .ok_or_else(|| not_found("workspace"))?;
    let root = canonicalize_existing(ws["root_path"].as_str().unwrap_or(""))
        .map_err(|e| bad(e.to_string()))?;
    let rel = q.get("path").cloned().unwrap_or_default();
    let dir = if rel.is_empty() {
        root.clone()
    } else {
        raxor_core::resolve_within(&root, &rel).map_err(|e| bad(e.to_string()))?
    };
    let branches = git_out(
        &dir,
        &[
            "for-each-ref",
            "--format=%(refname:short)%09%(HEAD)%09%(upstream:short)",
            "refs/heads",
        ],
    )
    .await
    .unwrap_or_default()
    .lines()
    .map(|l| {
        let mut p = l.split('\t');
        json!({ "name": p.next().unwrap_or(""),
            "current": p.next() == Some("*"),
            "upstream": p.next().filter(|s| !s.is_empty()) })
    })
    .collect::<Vec<_>>();
    let log = git_out(
        &dir,
        &[
            "log",
            "-30",
            "--date=iso-strict",
            "--format=%h%x09%ad%x09%an%x09%s%x09%D",
        ],
    )
    .await
    .unwrap_or_default()
    .lines()
    .map(|l| {
        let mut p = l.split('\t');
        json!({ "hash": p.next().unwrap_or(""), "date": p.next().unwrap_or(""),
            "author": p.next().unwrap_or(""), "subject": p.next().unwrap_or(""),
            "refs": p.next().unwrap_or("") })
    })
    .collect::<Vec<_>>();
    let submodules = git_out(&dir, &["submodule", "status", "--recursive"])
        .await
        .unwrap_or_default()
        .lines()
        .map(|l| {
            let state = l.chars().next().unwrap_or(' ');
            let rest = l[1..].trim();
            let mut p = rest.splitn(2, ' ');
            json!({ "hash": p.next().unwrap_or(""),
                "path": p.next().unwrap_or("").split(' ').next().unwrap_or(""),
                "state": match state {
                    '-' => "uninitialized", '+' => "modified",
                    'U' => "conflict", _ => "clean" } })
        })
        .collect::<Vec<_>>();
    // Nested repos (depth <= 2) so multi-repo workspaces list
    // every repo, submodules included.
    let mut repos = Vec::new();
    let mut stack = vec![(root.clone(), 0usize)];
    while let Some((d, depth)) = stack.pop() {
        if d.join(".git").exists() {
            repos.push(json!({
                "path": d.strip_prefix(&root).unwrap_or(&d)
                    .to_string_lossy(),
                "is_submodule": d.join(".git").is_file(),
            }));
        }
        if depth >= 2 {
            continue;
        }
        if let Ok(rd) = std::fs::read_dir(&d) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name == ".git" || name == "node_modules" || name == "target" {
                    continue;
                }
                let p = e.path();
                if p.is_dir() {
                    stack.push((p, depth + 1));
                }
            }
        }
        if repos.len() >= 100 {
            break;
        }
    }
    repos.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    Ok(Json(json!({
        "path": rel, "branches": branches, "log": log,
        "submodules": submodules, "repos": repos,
    }))
    .into_response())
}

// ---------- Wave B6: usage ledger (record-only) ----------

/// Fold ledger rows (seq order) into run + conversation totals.
/// `used`/`size` are context occupancy as reported and `cost` is the
/// agent's cumulative figure, so totals never sum snapshots: a run's
/// cost delta is its latest reported cost minus the conversation's
/// latest cost before the run (a drop means the agent reset its
/// counter, so the run delta is its latest figure). Conversation
/// cost total = sum of run deltas per currency, which telescopes to
/// the latest cumulative figure for a single session. No pricing
/// table: currencies/amounts are only ever as reported.
pub fn usage_totals(events: &[Value]) -> Value {
    #[derive(Default)]
    struct RunAcc {
        run_id: String,
        events: i64,
        used: Option<i64>,
        size: Option<i64>,
        cost_amount: Option<f64>,
        cost_currency: Option<String>,
        baseline_used: Option<i64>,
        baseline_cost: Option<(f64, Option<String>)>,
        first_at: Option<String>,
        last_at: Option<String>,
    }
    let mut runs: Vec<RunAcc> = Vec::new();
    let mut latest_used: Option<i64> = None;
    let mut latest_size: Option<i64> = None;
    let mut latest_cost: Option<(f64, Option<String>)> = None;
    for e in events {
        let run_id = e["run_id"].as_str().unwrap_or("").to_string();
        let idx = match runs.iter().position(|r| r.run_id == run_id) {
            Some(i) => i,
            None => {
                runs.push(RunAcc {
                    run_id,
                    baseline_used: latest_used,
                    baseline_cost: latest_cost.clone(),
                    first_at: e["created_at"].as_str().map(str::to_string),
                    ..Default::default()
                });
                runs.len() - 1
            }
        };
        let r = &mut runs[idx];
        r.events += 1;
        r.last_at = e["created_at"].as_str().map(str::to_string);
        if let Some(u) = e["used"].as_i64() {
            r.used = Some(u);
            latest_used = Some(u);
        }
        if let Some(s) = e["size"].as_i64() {
            r.size = Some(s);
            latest_size = Some(s);
        }
        if let Some(c) = e["cost_amount"].as_f64() {
            let cur = e["cost_currency"].as_str().map(str::to_string);
            r.cost_amount = Some(c);
            r.cost_currency = cur.clone();
            latest_cost = Some((c, cur));
        }
    }
    let mut cost_totals: Vec<(Option<String>, f64)> = Vec::new();
    let run_values: Vec<Value> = runs
        .iter()
        .map(|r| {
            let cost_delta = r.cost_amount.map(|c| match &r.baseline_cost {
                Some((base, cur)) if *cur == r.cost_currency && c >= *base => c - base,
                _ => c,
            });
            if let Some(d) = cost_delta {
                match cost_totals
                    .iter_mut()
                    .find(|(cur, _)| *cur == r.cost_currency)
                {
                    Some((_, total)) => *total += d,
                    None => cost_totals.push((r.cost_currency.clone(), d)),
                }
            }
            json!({
                "run_id": r.run_id,
                "events": r.events,
                "used": r.used,
                "size": r.size,
                "used_delta": match (r.used, r.baseline_used) {
                    (Some(u), Some(b)) => json!(u - b),
                    (Some(u), None) => json!(u),
                    _ => Value::Null,
                },
                "cost": r.cost_amount.map(|c| json!({
                    "amount": c, "currency": r.cost_currency })),
                "cost_delta": cost_delta.map(|d| json!({
                    "amount": d, "currency": r.cost_currency })),
                "first_at": r.first_at,
                "last_at": r.last_at,
            })
        })
        .collect();
    json!({
        "events": events.len(),
        "runs": run_values,
        "run_count": runs.len(),
        "latest": {
            "used": latest_used,
            "size": latest_size,
            "cost": latest_cost.map(|(c, cur)| json!({
                "amount": c, "currency": cur })),
        },
        "cost_totals": cost_totals.iter().map(|(cur, total)| json!({
            "amount": total, "currency": cur })).collect::<Vec<_>>(),
    })
}

async fn usage_events_for(st: &AppState, conversation_id: &str) -> Result<Vec<Value>, ApiError> {
    Ok(fetch_all(
        &st.pool,
        "SELECT * FROM usage_events WHERE conversation_id = ? ORDER BY seq",
        &[json!(conversation_id)],
    )
    .await?)
}

/// GET /api/v1/usage-events?conversation_id=&run_id= — raw ledger rows.
pub async fn list_usage_events(
    State(st): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    let (clauses, binds) = query_filter(&q, &["conversation_id", "run_id"]);
    let mut sql = "SELECT * FROM usage_events".to_string();
    if !clauses.is_empty() {
        sql.push_str(&format!(" WHERE {}", clauses.join(" AND ")));
    }
    sql.push_str(" ORDER BY seq LIMIT 1000");
    let rows = fetch_all(&st.pool, &sql, &binds).await?;
    Ok(Json(json!({ "items": rows })).into_response())
}

/// GET /api/v1/conversations/{id}/usage — conversation totals + per-run
/// breakdown. Empty totals (not 404) before the first run, so the
/// session dialog can render it for a brand-new conversation.
pub async fn conversation_usage(
    State(st): State<AppState>,
    Path(conv_id): Path<String>,
) -> ApiResult {
    let events = usage_events_for(&st, &conv_id).await?;
    let mut totals = usage_totals(&events);
    totals["conversation_id"] = json!(conv_id);
    // Wave R3: normalized request-level records for the same
    // conversation (delta sums; ACP snapshots latest-only).
    let rows = fetch_all(
        &st.pool,
        "SELECT * FROM usage_records WHERE conversation_id = ? \
         ORDER BY timestamp_ms, request_order, id",
        &[json!(conv_id)],
    )
    .await?;
    let records: Vec<raxor_execution::UsageRecord> = rows
        .iter()
        .map(crate::telemetry::row_to_usage_record)
        .collect();
    totals["request_usage"] = crate::telemetry::usage_summary_json(&records);
    // Last provider-reported context occupancy, for the composer
    // ring after reload / conversation switch: the live AG-UI
    // /context state is transient (never persisted), so without
    // this the ring fell back to a thread-text estimate far below
    // the real prefill (LI 2026-12-28: 4,643/32,000 shown vs
    // 13,311 prefilled). Records are ordered by
    // (timestamp_ms, request_order, id), so the latest matching
    // row is the last one. Only provider-reported delta rows with
    // input_tokens qualify — an estimated/tokenizer row must never
    // be relabelled provider_reported, and ACP snapshot rows carry
    // context_used_tokens, not input_tokens. Null (not zero) when
    // no provider count is known yet.
    totals["last_context"] = records
        .iter()
        .rev()
        .find(|r| {
            r.input_tokens.is_some()
                && r.accounting_source == raxor_execution::AccountingSource::ProviderReported
                && r.semantics == raxor_execution::UsageSemantics::Delta
        })
        .map(|r| {
            json!({
                "tokens": r.input_tokens,
                "source": "provider_reported",
                "model": r.model,
                "timestamp_ms": r.timestamp_ms,
                "request_order": r.request_order,
            })
        })
        .unwrap_or(Value::Null);
    Ok(Json(totals).into_response())
}

/// GET /api/v1/runs/{id}/usage — one run's totals, with its cost
/// delta measured against the conversation baseline before the run.
pub async fn run_usage(State(st): State<AppState>, Path(run_id): Path<String>) -> ApiResult {
    let run = fetch_one(
        &st.pool,
        "SELECT conversation_id FROM runs WHERE id = ?",
        &[json!(run_id.clone())],
    )
    .await?
    .ok_or_else(|| not_found("run"))?;
    let conv_id = run["conversation_id"].as_str().unwrap_or("").to_string();
    let events = usage_events_for(&st, &conv_id).await?;
    let totals = usage_totals(&events);
    let mine = totals["runs"]
        .as_array()
        .and_then(|rs| rs.iter().find(|r| r["run_id"] == run_id).cloned())
        .unwrap_or_else(|| {
            json!({"run_id": run_id, "events": 0, "used": null, "size": null,
                   "used_delta": null, "cost": null, "cost_delta": null})
        });
    Ok(Json(json!({
        "conversation_id": conv_id,
        "run": mine,
        "conversation": {
            "events": totals["events"],
            "run_count": totals["run_count"],
            "latest": totals["latest"],
            "cost_totals": totals["cost_totals"],
        },
    }))
    .into_response())
}

// ---------- Wave B7: prompt library (per-owner, no sharing) ----------

fn prompt_owner(
    identity: &Option<Extension<crate::auth::AuthIdentity>>,
) -> Result<String, ApiError> {
    identity
        .as_ref()
        .map(|Extension(id)| id.key_id.clone())
        .filter(|k| !k.is_empty())
        .ok_or_else(|| err(StatusCode::UNAUTHORIZED, "authenticated identity required"))
}

fn validate_prompt(title: &str, body: &str) -> Result<(), ApiError> {
    if title.trim().is_empty() {
        return Err(bad("title is required"));
    }
    if title.chars().count() > 200 {
        return Err(bad("title too long (max 200 chars)"));
    }
    if body.trim().is_empty() {
        return Err(bad("body is required"));
    }
    if body.chars().count() > 20_000 {
        return Err(bad("body too long (max 20000 chars)"));
    }
    Ok(())
}

async fn owned_prompt(st: &AppState, owner: &str, id: &str) -> Result<Value, ApiError> {
    // Owner-scoped: another owner's prompt is indistinguishable from
    // a missing one (no sharing, no existence leak).
    fetch_one(
        &st.pool,
        "SELECT * FROM saved_prompts WHERE id = ? AND owner_id = ?",
        &[json!(id), json!(owner)],
    )
    .await?
    .ok_or_else(|| not_found("saved prompt"))
}

/// GET /api/v1/saved-prompts?q= — caller's prompts only, newest
/// updated first; q searches title+body case-insensitively.
pub async fn list_saved_prompts(
    State(st): State<AppState>,
    identity: Option<Extension<crate::auth::AuthIdentity>>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    let owner = prompt_owner(&identity)?;
    let rows = fetch_all(
        &st.pool,
        "SELECT * FROM saved_prompts WHERE owner_id = ? \
         ORDER BY updated_at DESC, created_at DESC LIMIT 500",
        &[json!(owner)],
    )
    .await?;
    let needle = q
        .get("q")
        .map(|v| v.trim().to_lowercase())
        .unwrap_or_default();
    let rows: Vec<Value> = if needle.is_empty() {
        rows
    } else {
        rows.into_iter()
            .filter(|r| {
                r["title"]
                    .as_str()
                    .unwrap_or("")
                    .to_lowercase()
                    .contains(&needle)
                    || r["body"]
                        .as_str()
                        .unwrap_or("")
                        .to_lowercase()
                        .contains(&needle)
            })
            .collect()
    };
    Ok(Json(json!({ "items": rows })).into_response())
}

/// POST /api/v1/saved-prompts {title, body} — owner is always the
/// authenticated key; any owner_id in the body is ignored.
pub async fn create_saved_prompt(
    State(st): State<AppState>,
    identity: Option<Extension<crate::auth::AuthIdentity>>,
    Json(body): Json<Value>,
) -> ApiResult {
    let owner = prompt_owner(&identity)?;
    let title = body["title"].as_str().unwrap_or("").trim().to_string();
    let text = body["body"].as_str().unwrap_or("").to_string();
    validate_prompt(&title, &text)?;
    let id = new_id();
    let now = now_rfc3339();
    execute(
        &st.pool,
        "INSERT INTO saved_prompts (id,owner_id,title,body,created_at,updated_at) \
         VALUES (?,?,?,?,?,?)",
        &[
            json!(id),
            json!(owner),
            json!(title),
            json!(text),
            json!(now.clone()),
            json!(now),
        ],
    )
    .await?;
    let row = owned_prompt(&st, &owner, &id).await?;
    Ok((StatusCode::CREATED, Json(row)).into_response())
}

pub async fn get_saved_prompt(
    State(st): State<AppState>,
    identity: Option<Extension<crate::auth::AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    let owner = prompt_owner(&identity)?;
    Ok(Json(owned_prompt(&st, &owner, &id).await?).into_response())
}

pub async fn patch_saved_prompt(
    State(st): State<AppState>,
    identity: Option<Extension<crate::auth::AuthIdentity>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    let owner = prompt_owner(&identity)?;
    let cur = owned_prompt(&st, &owner, &id).await?;
    let title = body["title"]
        .as_str()
        .map(|t| t.trim().to_string())
        .unwrap_or_else(|| cur["title"].as_str().unwrap_or("").to_string());
    let text = body["body"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| cur["body"].as_str().unwrap_or("").to_string());
    validate_prompt(&title, &text)?;
    execute(
        &st.pool,
        "UPDATE saved_prompts SET title=?, body=?, updated_at=? \
         WHERE id=? AND owner_id=?",
        &[
            json!(title),
            json!(text),
            json!(now_rfc3339()),
            json!(id.clone()),
            json!(owner.clone()),
        ],
    )
    .await?;
    Ok(Json(owned_prompt(&st, &owner, &id).await?).into_response())
}

pub async fn delete_saved_prompt(
    State(st): State<AppState>,
    identity: Option<Extension<crate::auth::AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    let owner = prompt_owner(&identity)?;
    let n = execute(
        &st.pool,
        "DELETE FROM saved_prompts WHERE id=? AND owner_id=?",
        &[json!(id), json!(owner)],
    )
    .await?;
    if n == 0 {
        return Err(not_found("saved prompt"));
    }
    Ok(Json(json!({ "deleted": true })).into_response())
}

// ---------- Wave D4: git-status (read-only, bound-root checked) ----------

/// Parse `git status --porcelain=v2 --branch` output. Pure, so the
/// branch/head/dirty semantics are unit-testable without a repo.
pub fn parse_git_status_porcelain_v2(out: &str) -> Value {
    let mut branch: Option<String> = None;
    let mut head: Option<String> = None;
    let mut upstream: Option<String> = None;
    let (mut ahead, mut behind) = (0i64, 0i64);
    let (mut staged, mut unstaged, mut untracked, mut conflicted, mut entries) =
        (0i64, 0i64, 0i64, 0i64, 0i64);
    let mut changes: Vec<Value> = Vec::new();
    for line in out.lines() {
        if let Some(rest) = line.strip_prefix("# branch.oid ") {
            if rest != "(initial)" {
                head = Some(rest.trim().to_string());
            }
        } else if let Some(rest) = line.strip_prefix("# branch.head ") {
            let rest = rest.trim();
            if !rest.starts_with("(detached") {
                branch = Some(rest.to_string());
            }
        } else if let Some(rest) = line.strip_prefix("# branch.upstream ") {
            upstream = Some(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("# branch.ab ") {
            for part in rest.split_whitespace() {
                if let Some(n) = part.strip_prefix('+') {
                    ahead = n.parse().unwrap_or(0);
                } else if let Some(n) = part.strip_prefix('-') {
                    behind = n.parse().unwrap_or(0);
                }
            }
        } else if line.starts_with("? ") {
            untracked += 1;
            entries += 1;
            changes
                .push(json!({ "path": line.strip_prefix("? ").unwrap_or(line), "status": "??" }));
        } else if line.starts_with("u ") {
            conflicted += 1;
            entries += 1;
            let path = line.splitn(11, ' ').nth(10).unwrap_or("");
            changes.push(json!({ "path": path, "status": "UU" }));
        } else if line.starts_with("1 ") || line.starts_with("2 ") {
            let fields: Vec<&str> = line
                .splitn(if line.starts_with("2 ") { 10 } else { 9 }, ' ')
                .collect();
            if let (Some(xy), Some(path)) = (fields.get(1), fields.last()) {
                changes.push(json!({
                    "path": path.split('\t').next().unwrap_or(path),
                    "status": xy }));
            }
            entries += 1;
            let xy = line.split_whitespace().nth(1).unwrap_or("..");
            let mut chars = xy.chars();
            if let Some(x) = chars.next() {
                if x != '.' {
                    staged += 1;
                }
            }
            if let Some(y) = chars.next() {
                if y != '.' {
                    unstaged += 1;
                }
            }
        }
        // "! " ignored entries are not requested and never counted.
    }
    json!({
        "branch": branch,
        "detached": branch.is_none(),
        "head": head,
        "upstream": upstream,
        "ahead": ahead,
        "behind": behind,
        "dirty": entries > 0,
        "staged": staged,
        "unstaged": unstaged,
        "untracked": untracked,
        "conflicted": conflicted,
        "entries": entries,
        "changes": changes,
    })
}

const GIT_STATUS_CACHE_TTL: std::time::Duration = std::time::Duration::from_millis(1500);
const GIT_STATUS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// GET /api/v1/workspaces/{id}/git-status[?worktree_id=&path=&fresh=1]
/// Read-only host git state for the bound workspace/worktree root.
/// Bound-root checked: `path` (and the worktree) must resolve inside
/// the bound root; status entries are pathspec-limited to the target
/// dir, so a workspace inside a larger repo never reports outside
/// files. Cached ~1.5s (`fresh=1` bypasses); git runs with a 2s
/// timeout and GIT_OPTIONAL_LOCKS=0 (no index writes). A non-git
/// root returns 200 `is_git:false` so projections fall back to
/// derived state instead of erroring.
pub async fn workspace_git_status(
    State(st): State<AppState>,
    Path(ws_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    let ws = fetch_one(
        &st.pool,
        "SELECT * FROM workspaces WHERE id=?",
        &[json!(ws_id.clone())],
    )
    .await?
    .ok_or_else(|| not_found("workspace"))?;
    let mut bound = canonicalize_existing(ws["root_path"].as_str().unwrap_or(""))
        .map_err(|e| bad(e.to_string()))?;
    let mut worktree_id: Option<String> = None;
    if let Some(wt_id) = q.get("worktree_id").filter(|v| !v.is_empty()) {
        let wt = fetch_one(
            &st.pool,
            "SELECT * FROM workspace_worktrees WHERE id=? AND workspace_id=?",
            &[json!(wt_id), json!(ws_id.clone())],
        )
        .await?
        .ok_or_else(|| not_found("worktree for workspace"))?;
        bound = canonicalize_existing(wt["root_path"].as_str().unwrap_or(""))
            .map_err(|e| bad(e.to_string()))?;
        worktree_id = Some(wt_id.clone());
    }
    let target = match q.get("path").filter(|v| !v.is_empty()) {
        Some(rel) => {
            let resolved =
                raxor_core::resolve_within(&bound, rel).map_err(|e| bad(e.to_string()))?;
            if resolved.is_file() {
                resolved
                    .parent()
                    .map(|p| p.to_path_buf())
                    .unwrap_or(bound.clone())
            } else {
                resolved
            }
        }
        None => bound.clone(),
    };
    if !target.is_dir() {
        return Err(bad("git-status target is not a directory"));
    }
    let cache_key = format!(
        "{}|{}|{}",
        ws_id,
        worktree_id.as_deref().unwrap_or(""),
        target.display()
    );
    let fresh = q
        .get("fresh")
        .map(|v| v == "1" || v == "true")
        .unwrap_or(false);
    if !fresh {
        if let Ok(cache) = st.git_status_cache.lock() {
            if let Some((at, value)) = cache.get(&cache_key) {
                if at.elapsed() < GIT_STATUS_CACHE_TTL {
                    let mut hit = value.clone();
                    hit["cached"] = json!(true);
                    return Ok(Json(hit).into_response());
                }
            }
        }
    }
    let output = tokio::time::timeout(
        GIT_STATUS_TIMEOUT,
        tokio::process::Command::new("git")
            .arg("-C")
            .arg(&target)
            .args([
                "status",
                "--porcelain=v2",
                "--branch",
                "--untracked-files=normal",
                "--",
                ".",
            ])
            .env("GIT_OPTIONAL_LOCKS", "0")
            .output(),
    )
    .await;
    let base = json!({
        "workspace_id": ws_id,
        "worktree_id": worktree_id,
        "root": bound.to_string_lossy(),
        "path": target.strip_prefix(&bound)
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default(),
        "source": "git-status",
        "checked_at": now_rfc3339(),
        "cached": false,
    });
    let value = match output {
        Err(_) => {
            return Err(err(
                StatusCode::GATEWAY_TIMEOUT,
                "git status timed out (2s)",
            ))
        }
        Ok(Err(e)) => {
            return Err(err(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("git spawn failed: {e}"),
            ))
        }
        Ok(Ok(out)) if out.status.success() => {
            let mut v = base;
            v["is_git"] = json!(true);
            if let (Some(dst), Some(src)) = (
                v.as_object_mut(),
                parse_git_status_porcelain_v2(&String::from_utf8_lossy(&out.stdout)).as_object(),
            ) {
                for (k, val) in src {
                    dst.insert(k.clone(), val.clone());
                }
            }
            v
        }
        Ok(Ok(out)) => {
            let stderr = String::from_utf8_lossy(&out.stderr).to_string();
            if stderr.contains("not a git repository") {
                let mut v = base;
                v["is_git"] = json!(false);
                v["branch"] = Value::Null;
                v["head"] = Value::Null;
                v["dirty"] = Value::Null;
                v
            } else {
                return Err(err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("git status failed: {}", stderr.trim()),
                ));
            }
        }
    };
    if let Ok(mut cache) = st.git_status_cache.lock() {
        cache.insert(cache_key, (std::time::Instant::now(), value.clone()));
    }
    Ok(Json(value).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_parsing() {
        assert_eq!(parse_range("bytes=0-99", 1000), Some((0, 99)));
        assert_eq!(parse_range("bytes=500-", 1000), Some((500, 999)));
        assert_eq!(parse_range("bytes=-100", 1000), Some((900, 999)));
        assert_eq!(parse_range("bytes=2000-", 1000), None);
        assert_eq!(parse_range("bytes=0-9999", 1000), Some((0, 999)));
    }

    #[test]
    fn zip_central_directory_listing() {
        // Minimal stored zip built by hand: one entry a.txt.
        let name = b"a.txt";
        let data = b"hello";
        let mut z = Vec::new();
        z.extend_from_slice(b"PK\x03\x04");
        z.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        z.extend_from_slice(&0u32.to_le_bytes()); // crc (unchecked)
        z.extend_from_slice(&(data.len() as u32).to_le_bytes());
        z.extend_from_slice(&(data.len() as u32).to_le_bytes());
        z.extend_from_slice(&(name.len() as u16).to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(name);
        z.extend_from_slice(data);
        let cd_start = z.len() as u32;
        z.extend_from_slice(b"PK\x01\x02");
        z.extend_from_slice(&[20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        z.extend_from_slice(&0u32.to_le_bytes());
        z.extend_from_slice(&(data.len() as u32).to_le_bytes());
        z.extend_from_slice(&(data.len() as u32).to_le_bytes());
        z.extend_from_slice(&(name.len() as u16).to_le_bytes());
        z.extend_from_slice(&[0u8; 12]);
        z.extend_from_slice(&0u32.to_le_bytes());
        z.extend_from_slice(name);
        let cd_size = z.len() as u32 - cd_start;
        z.extend_from_slice(b"PK\x05\x06");
        z.extend_from_slice(&[0, 0, 0, 0]);
        z.extend_from_slice(&1u16.to_le_bytes());
        z.extend_from_slice(&1u16.to_le_bytes());
        z.extend_from_slice(&cd_size.to_le_bytes());
        z.extend_from_slice(&cd_start.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        let entries = zip_entries(&z);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["name"], "a.txt");
        assert_eq!(entries[0]["size"], 5);
    }
}

/// Editor card file read/write (LI 2026-12-30): workspace
/// containment, 2 MiB cap, binary rejection, hash conflict
/// detection on save (expected_hash from read).
fn workspace_file_path(ws: &Value, rel: &str) -> Result<std::path::PathBuf, ApiError> {
    let root = canonicalize_existing(ws["root_path"].as_str().unwrap_or(""))
        .map_err(|e| bad(e.to_string()))?;
    raxor_core::resolve_within(&root, rel).map_err(|e| bad(e.to_string()))
}

pub async fn workspace_file_read(
    State(st): State<AppState>,
    Path(ws_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    let ws = fetch_one(
        &st.pool,
        "SELECT * FROM workspaces WHERE id=?",
        &[json!(ws_id)],
    )
    .await?
    .ok_or_else(|| not_found("workspace"))?;
    let rel = q.get("path").cloned().unwrap_or_default();
    let path = workspace_file_path(&ws, &rel)?;
    let meta = std::fs::metadata(&path).map_err(|e| bad(e.to_string()))?;
    if !meta.is_file() {
        return Err(bad("not a file"));
    }
    if meta.len() > 2 * 1024 * 1024 {
        return Err(bad("file too large to edit (2 MiB cap)"));
    }
    let bytes = std::fs::read(&path).map_err(|e| bad(e.to_string()))?;
    if bytes.contains(&0) {
        return Err(bad("binary file cannot be edited"));
    }
    let content = String::from_utf8(bytes).map_err(|_| bad("file is not valid UTF-8"))?;
    Ok(Json(json!({
        "path": rel,
        "content": content,
        "hash": raxor_core::hash_token(&content),
        "size": meta.len(),
    }))
    .into_response())
}

#[derive(serde::Deserialize)]
pub struct WorkspaceFileWrite {
    pub path: String,
    pub content: String,
    pub expected_hash: Option<String>,
}

pub async fn workspace_file_write(
    State(st): State<AppState>,
    Path(ws_id): Path<String>,
    Json(body): Json<WorkspaceFileWrite>,
) -> ApiResult {
    if body.content.len() > 2 * 1024 * 1024 {
        return Err(bad("content too large (2 MiB cap)"));
    }
    let ws = fetch_one(
        &st.pool,
        "SELECT * FROM workspaces WHERE id=?",
        &[json!(ws_id)],
    )
    .await?
    .ok_or_else(|| not_found("workspace"))?;
    let path = workspace_file_path(&ws, &body.path)?;
    if let Some(expected) = &body.expected_hash {
        let current = std::fs::read_to_string(&path).unwrap_or_default();
        if raxor_core::hash_token(&current) != *expected {
            return Err(err(
                axum::http::StatusCode::CONFLICT,
                "file changed on disk since it was opened",
            ));
        }
    }
    std::fs::write(&path, &body.content).map_err(|e| bad(e.to_string()))?;
    Ok(Json(json!({
        "path": body.path,
        "hash": raxor_core::hash_token(&body.content),
        "size": body.content.len(),
    }))
    .into_response())
}

/// Raw workspace file for editor preview card (image/pdf/
/// audio/video/binary), containment + 25 MiB cap.
pub async fn workspace_file_raw(
    State(st): State<AppState>,
    Path(ws_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    let ws = fetch_one(
        &st.pool,
        "SELECT * FROM workspaces WHERE id=?",
        &[json!(ws_id)],
    )
    .await?
    .ok_or_else(|| not_found("workspace"))?;
    let rel = q.get("path").cloned().unwrap_or_default();
    let path = workspace_file_path(&ws, &rel)?;
    let meta = std::fs::metadata(&path).map_err(|e| bad(e.to_string()))?;
    if !meta.is_file() || meta.len() > 25 * 1024 * 1024 {
        return Err(bad("not a previewable file (25 MiB cap)"));
    }
    let bytes = std::fs::read(&path).map_err(|e| bad(e.to_string()))?;
    let ext = rel.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    let mime = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "m4a" => "audio/mp4",
        "ogg" => "audio/ogg",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    };
    Ok(([(axum::http::header::CONTENT_TYPE, mime)], bytes).into_response())
}
