//! Wave C: autonomous conversion (docs/WORKFLOW-AUTONOMOUS.md).
//!
//! Convert -> dry-run the same pinned input in the Wave B sandbox
//! -> compare the result with the source chat's expected output
//! (exact normalized compare for deterministic outputs, LLM-judge
//! fuzzy compare for `agent_task`/semantic final output) ->
//! bounded repair iterations (deterministic repairs first, then a
//! designated-profile reviser) -> publish **only** on an
//! equivalence pass, with the evidence copied into the published
//! revision provenance. Fail/inconclusive leaves the proposal
//! unpublished with human-readable reasons and next actions.
//! Mocked dry-run steps are labelled not proven and block an
//! autonomous publish: a recorded replay proves wiring, not
//! execution. Manual publish remains available and warns when no
//! equivalence pass exists (see `workflows::publish_proposal_inner`).
use crate::auth::AuthIdentity;
use crate::db::{fetch_all, fetch_one};
use crate::routes::{err, not_found, ApiError, ApiResult};
use crate::workflows::{
    gate, owned_proposal, owner, publish_proposal_inner, resolve_source_scope,
    revise_proposal_inner, scope_command_from_record,
};
use crate::AppState;
use axum::{
    extract::{Extension, Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use raxor_core::{new_id, now_rfc3339};
use raxor_workflow::template::{canonical_json, sha256_hex};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;

pub const EQUIVALENCE_SCHEMA: &str = "raxor.workflow-equivalence.v1";
pub const EVIDENCE_SCHEMA: &str = "raxor.workflow-autonomous-evidence.v1";
pub const DEFAULT_MAX_REPAIRS: u64 = 3;
pub const MAX_REPAIRS_CAP: u64 = 5;
pub const DEFAULT_JUDGE_THRESHOLD: f64 = 0.8;
const LLM_TIMEOUT: Duration = Duration::from_secs(180);

// ---------- small helpers ----------

fn excerpt(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(max).collect::<String>())
    }
}

/// Text normalization for exact compare (documented whitespace
/// policy): CRLF/CR -> LF, trailing whitespace trimmed per line,
/// leading/trailing blank lines removed. Internal spacing and
/// case are significant — this is an exact compare, not fuzzy.
pub fn normalize_text(s: &str) -> String {
    let unified = s.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = unified.lines().map(|l| l.trim_end()).collect();
    let mut start = 0;
    let mut end = lines.len();
    while start < end && lines[start].trim().is_empty() {
        start += 1;
    }
    while end > start && lines[end - 1].trim().is_empty() {
        end -= 1;
    }
    lines[start..end].join("\n")
}

/// Strip dry-run anchors (and only those) recursively before an
/// exact JSON compare: `_dry_run` is bookkeeping, not output.
pub fn strip_anchors(v: &Value) -> Value {
    match v {
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(k, _)| k.as_str() != "_dry_run")
                .map(|(k, v)| (k.clone(), strip_anchors(v)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(strip_anchors).collect()),
        other => other.clone(),
    }
}

fn text_of(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Object(map) => {
            if let Some(t) = map.get("text").and_then(|t| t.as_str()) {
                if !t.is_empty() {
                    return Some(t.to_string());
                }
            }
            for key in ["output", "result", "recorded_result", "value"] {
                if let Some(inner) = map.get(key) {
                    if let Some(t) = text_of(inner) {
                        return Some(t);
                    }
                }
            }
            None
        }
        _ => None,
    }
}

fn first_diff(expected: &str, actual: &str) -> String {
    let e: Vec<char> = expected.chars().collect();
    let a: Vec<char> = actual.chars().collect();
    let mut i = 0;
    while i < e.len().min(a.len()) && e[i] == a[i] {
        i += 1;
    }
    let ctx = |v: &[char]| -> String {
        let from = i.saturating_sub(40);
        let to = (i + 80).min(v.len());
        v[from..to].iter().collect()
    };
    format!(
        "first difference at char {i}: expected …{}… vs actual …{}…",
        excerpt(&ctx(&e), 120),
        excerpt(&ctx(&a), 120)
    )
}

/// Exact normalized compare. Returns (pass, detail).
/// - expected string: compare against the actual's text form
///   (`text` field / recorded result / the string itself); a
///   `source_final_answer_excerpt` actual passes when it is the
///   (possibly truncated) prefix of the expected final answer —
///   that is the deterministic conversion's example-output shape,
///   and the truncation is named in the detail.
/// - expected object/array/number/bool: canonical-JSON equality
///   of the anchor-stripped actual (key order insignificant,
///   everything else exact).
pub fn exact_compare(expected: &Value, actual: &Value) -> (bool, String) {
    let actual = strip_anchors(actual);
    if let Some(expected_text) = expected.as_str() {
        let expected_norm = normalize_text(expected_text);
        // The deterministic conversion's final_answer transition
        // merges upstream output (which may carry its own `text`)
        // and records the source answer as an excerpt; the excerpt
        // is the comparable final answer, not the upstream text.
        if actual["source_final_answer_excerpt"].is_string() {
            let ex = actual["source_final_answer_excerpt"].as_str().unwrap();
            let ex_norm = normalize_text(ex);
            if !ex_norm.is_empty() && expected_norm.starts_with(&ex_norm) {
                return (
                    true,
                    "final-answer excerpt matches the expected answer \
                     (excerpt may be truncated; full text not compared)"
                        .into(),
                );
            }
            return (
                false,
                format!(
                    "final-answer excerpt mismatch: {}",
                    first_diff(&expected_norm, &ex_norm)
                ),
            );
        }
        if let Some(actual_text) = text_of(&actual) {
            let actual_norm = normalize_text(&actual_text);
            if actual_norm == expected_norm {
                return (true, "exact text match (normalized whitespace)".into());
            }
            return (
                false,
                format!(
                    "exact text mismatch: {}",
                    first_diff(&expected_norm, &actual_norm)
                ),
            );
        }
        return (
            false,
            "actual output has no text form to compare exactly".into(),
        );
    }
    let e = canonical_json(expected);
    let a = canonical_json(&actual);
    if e == a {
        (true, "exact canonical-JSON match".into())
    } else {
        (
            false,
            format!(
                "exact JSON mismatch: expected {} vs actual {}",
                excerpt(&e, 240),
                excerpt(&a, 240)
            ),
        )
    }
}

/// Parse a judge/reviser JSON object from model text: plain JSON,
/// a ```json fence, or the first balanced {...} span.
pub fn parse_json_object(text: &str) -> Option<Value> {
    let trimmed = text.trim();
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        if v.is_object() {
            return Some(v);
        }
    }
    if let Some(start) = trimmed.find('{') {
        // Try progressively shorter suffixes ending at each '}'.
        let bytes = trimmed.as_bytes();
        for end in (start..bytes.len()).rev() {
            if bytes[end] == b'}' {
                if let Ok(v) = serde_json::from_str::<Value>(&trimmed[start..=end]) {
                    if v.is_object() {
                        return Some(v);
                    }
                }
            }
        }
    }
    None
}

// ---------- profiles / LLM ----------

async fn load_profile(st: &AppState, profile_id: &str) -> Option<Value> {
    fetch_one(
        &st.pool,
        "SELECT * FROM profiles WHERE id = ? ORDER BY revision DESC LIMIT 1",
        &[json!(profile_id)],
    )
    .await
    .ok()
    .flatten()
}

/// One direct-LLM completion (no tools), collected with a timeout.
/// Used by the judge; the reviser may add readonly tools.
async fn llm_text(
    st: &AppState,
    owner_id: &str,
    conversation_id: &str,
    profile: &Value,
    messages: Vec<Value>,
) -> Result<(String, Value), String> {
    let cfg = crate::llm::LlmConfig::from_profile(profile)?;
    let (mut rx, handle) = crate::llm::stream_chat(&cfg, messages)?;
    let collect = async {
        let mut text = String::new();
        let mut usage = None;
        let mut model = None;
        while let Some(event) = rx.recv().await {
            match event {
                crate::llm::LlmStreamEvent::Connected => {}
                crate::llm::LlmStreamEvent::Delta(d) => text.push_str(&d),
                crate::llm::LlmStreamEvent::Reasoning(_) => {}
                crate::llm::LlmStreamEvent::Done {
                    usage: u, model: m, ..
                } => {
                    usage = u;
                    model = m;
                    break;
                }
                crate::llm::LlmStreamEvent::Error(e) => return Err(e),
            }
        }
        Ok::<_, String>((text, usage, model))
    };
    let (text, usage, model) = match tokio::time::timeout(LLM_TIMEOUT, collect).await {
        Ok(r) => r?,
        Err(_) => {
            handle.abort();
            return Err(format!(
                "LLM profile {} timed out after {}s",
                profile["id"].as_str().unwrap_or("?"),
                LLM_TIMEOUT.as_secs()
            ));
        }
    };
    crate::llm::record_llm_usage(
        &st.pool,
        Some(owner_id),
        &cfg,
        usage,
        model.as_deref(),
        crate::llm::LlmUsageLinks {
            conversation_id: Some(conversation_id.to_string()),
            ..Default::default()
        },
    )
    .await;
    Ok((
        text,
        json!({
            "profile_id": profile["id"],
            "profile_revision": profile["revision"],
            "model": model.unwrap_or_else(|| cfg.model.clone()),
            "executor_kind": "llm",
        }),
    ))
}

/// Reviser completion: direct LLM, with the Wave A tool loop
/// restricted to readonly builtin tools (read/grep/glob, MCP
/// dropped, mutating/shell/network denied) when the profile has
/// tools enabled and a workspace root is bound. The reviser only
/// ever *proposes* JSON; validation/publish stay server-side.
async fn reviser_text(
    st: &AppState,
    owner_id: &str,
    conversation_id: &str,
    autonomous_id: &str,
    profile: &Value,
    messages: Vec<Value>,
) -> Result<(String, Value), String> {
    let mut tools_cfg = crate::llm_tools::tools_config_from_profile(profile)
        .map_err(|e| format!("reviser tools config: {e}"))?;
    tools_cfg
        .builtin
        .retain(|t| matches!(t.as_str(), "read" | "grep" | "glob"));
    tools_cfg.mcp_servers.clear();
    let root = {
        let conv = fetch_one(
            &st.pool,
            "SELECT primary_workspace_id, primary_worktree_id FROM conversations WHERE id = ?",
            &[json!(conversation_id)],
        )
        .await
        .ok()
        .flatten();
        match conv {
            Some(c) => {
                crate::llm_tools::bound_root(
                    st,
                    c["primary_workspace_id"].as_str(),
                    c["primary_worktree_id"].as_str(),
                )
                .await
            }
            None => None,
        }
    };
    if !tools_cfg.enabled || tools_cfg.builtin.is_empty() || root.is_none() {
        let (text, mut meta) = llm_text(st, owner_id, conversation_id, profile, messages).await?;
        meta["tool_loop"] = json!(
            "not_available: tools disabled on profile or no workspace bound; plain completion used"
        );
        return Ok((text, meta));
    }
    let cfg = crate::llm::LlmConfig::from_profile(profile)?;
    let prepared = crate::llm_tools::prepare_tools(&tools_cfg, root, &st.cfg.sandbox).await?;
    let offered = prepared.tool_names();
    let (event_tx, mut event_rx) = tokio::sync::mpsc::channel::<crate::llm_tools::LoopEvent>(256);
    let ctx = crate::llm_tools::LoopContext {
        st: st.clone(),
        cfg: cfg.clone(),
        tools_cfg,
        prepared,
        gate: crate::llm_tools::GateContext {
            owner_id: Some(owner_id.to_string()),
            conversation_id: conversation_id.to_string(),
            run_id: autonomous_id.to_string(),
            workspace_id: None,
            worktree_id: None,
            rules: json!({"readOnly": "allow", "mutating": "deny",
                          "shell": "deny", "network": "deny",
                          "extraDir": "deny"}),
            workflow: None,
        },
        deadline: std::time::Instant::now() + LLM_TIMEOUT,
        deadline_label: format!("autonomous reviser deadline ({}s)", LLM_TIMEOUT.as_secs()),
        cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        steer: None,
    };
    let mut handle = tokio::spawn(crate::llm_tools::run_loop(ctx, messages, event_tx));
    let outcome = loop {
        tokio::select! {
            event = event_rx.recv() => {
                if event.is_none() {
                    break (&mut handle).await;
                }
            }
            done = &mut handle => break done,
        }
    };
    let outcome = outcome
        .map_err(|e| format!("reviser tool loop panicked: {e}"))?
        .map_err(|e| e.message())?;
    crate::llm::record_llm_usage(
        &st.pool,
        Some(owner_id),
        &cfg,
        outcome.usage,
        outcome.model.as_deref(),
        crate::llm::LlmUsageLinks {
            conversation_id: Some(conversation_id.to_string()),
            ..Default::default()
        },
    )
    .await;
    Ok((
        outcome.text,
        json!({
            "profile_id": profile["id"],
            "profile_revision": profile["revision"],
            "model": outcome.model.unwrap_or_else(|| cfg.model.clone()),
            "executor_kind": "llm",
            "tool_loop": "readonly builtin tools (read/grep/glob), MCP dropped",
            "tools_offered": offered,
            "tool_records": outcome.tool_records,
            "turns": outcome.turns,
        }),
    ))
}

// ---------- expected output capture ----------

/// Capture the expected output from the proposal's source scope
/// (the same scope it was converted from): final assistant text,
/// first user prompt, and per-transition recorded tool results
/// via classification source refs. Explicit overrides in the
/// request win and are labelled as such.
async fn capture_expected(st: &AppState, proposal: &Value, body: &Value) -> Value {
    let conversation_id = proposal["conversation_id"].as_str().unwrap_or_default();
    let scope = scope_command_from_record(&proposal["source_scope_json"]);
    let source = resolve_source_scope(st, conversation_id, &scope).await.ok();
    let (mut final_text, mut prompt_text) = (String::new(), String::new());
    let mut per_transition = serde_json::Map::new();
    if let Some(source) = &source {
        for m in &source.messages {
            if m.role == "user" && prompt_text.is_empty() {
                prompt_text = m.text.clone();
            }
            if m.role == "assistant" {
                let mut text = m.text.clone();
                if text.trim().is_empty() {
                    text = m
                        .parts
                        .iter()
                        .filter(|p| p.part["type"] == "text")
                        .filter_map(|p| p.part["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                }
                if !text.trim().is_empty() {
                    final_text = text;
                }
            }
        }
        if let Some(classifications) = proposal["classifications_json"].as_array() {
            for c in classifications {
                let key = c["transition_key"].as_str().unwrap_or_default();
                if key.is_empty() {
                    continue;
                }
                if let Some(refs) = c["source_refs"].as_array() {
                    for r in refs {
                        let (Some(mid), Some(idx)) = (
                            r["message_id"].as_str(),
                            r["part_index"].as_u64().map(|i| i as usize),
                        ) else {
                            continue;
                        };
                        if let Some(part) = source
                            .messages
                            .iter()
                            .find(|m| m.id == mid)
                            .and_then(|m| m.parts.iter().find(|p| p.index == idx))
                        {
                            if part.part["type"] == "tool-call" && !part.part["result"].is_null() {
                                per_transition.insert(key.to_string(), part.part["result"].clone());
                            }
                        }
                    }
                }
            }
        }
    }
    let mut expected = json!({
        "schema_version": "raxor.workflow-expected-output.v1",
        "source": "proposal_source_scope",
        "source_hash": proposal["source_hash"],
        "prompt_text": prompt_text,
        "final_text": final_text,
        "per_transition": Value::Object(per_transition),
    });
    if let Some(v) = body.get("expected_output").filter(|v| !v.is_null()) {
        expected["final_output"] = v.clone();
        expected["source"] = json!("explicit_override");
    }
    if let Some(t) = body["expected_text"].as_str() {
        expected["final_text"] = json!(t);
        expected["source"] = json!("explicit_override");
    }
    if let Some(map) = body["expected_transitions"].as_object() {
        for (k, v) in map {
            expected["per_transition"][k] = v.clone();
        }
        expected["source"] = json!("explicit_override");
    }
    expected["expected_hash"] = json!(sha256_hex(canonical_json(&expected).as_bytes()));
    expected
}

// ---------- equivalence checker ----------

struct JudgeConfig {
    profile_id: Option<String>,
    threshold: f64,
}

/// Fuzzy semantic compare via the designated judge profile.
/// Judge failure (no profile, ACP profile, provider error,
/// unparseable verdict) is inconclusive — never a pass.
#[allow(clippy::too_many_arguments)]
async fn judge_compare(
    st: &AppState,
    owner_id: &str,
    conversation_id: &str,
    cfg: &JudgeConfig,
    what: &str,
    expected_text: &str,
    actual_text: &str,
) -> Value {
    let base = json!({
        "kind": "fuzzy_llm_judge",
        "threshold": cfg.threshold,
        "judge_profile_id": cfg.profile_id,
    });
    let inconclusive = |reason: String| {
        let mut v = base.clone();
        v["status"] = json!("inconclusive");
        v["score"] = Value::Null;
        v["rationale"] = json!(reason);
        v
    };
    let Some(profile_id) = &cfg.profile_id else {
        return inconclusive(
            "no judge profile designated; semantic output cannot be \
             proven equivalent (designate a direct-LLM profile)"
                .into(),
        );
    };
    let Some(profile) = load_profile(st, profile_id).await else {
        return inconclusive(format!("judge profile {profile_id} not found"));
    };
    if profile["executor_kind"].as_str() != Some("llm") {
        return inconclusive(format!(
            "judge profile {profile_id} is executor_kind={} — only \
             direct-LLM profiles can judge (an ACP judge session is \
             not wired into the autonomous loop)",
            profile["executor_kind"].as_str().unwrap_or("acp")
        ));
    }
    let prompt = format!(
        "You are an equivalence judge for an autonomously converted \
         workflow. Decide whether the ACTUAL output is semantically \
         equivalent to the EXPECTED output from the source chat for \
         {what}: same substantive result, facts, and outcome. \
         Wording, formatting, and ordering differences that do not \
         change meaning are equivalent; missing, extra, or \
         contradictory substance is not.\n\n\
         Reply with ONLY a JSON object: \
         {{\"score\": <0..1>, \"equivalent\": <true|false>, \
         \"rationale\": \"<one or two sentences>\"}}\n\n\
         EXPECTED:\n{}\n\nACTUAL:\n{}",
        excerpt(expected_text, 8000),
        excerpt(actual_text, 8000)
    );
    let messages = vec![
        json!({"role": "system", "content":
            "You are an equivalence judge; reply with strict JSON only."}),
        json!({"role": "user", "content": prompt}),
    ];
    let (text, meta) = match llm_text(st, owner_id, conversation_id, &profile, messages).await {
        Ok(r) => r,
        Err(e) => return inconclusive(format!("judge call failed: {e}")),
    };
    let Some(verdict) = parse_json_object(&text) else {
        return inconclusive(format!(
            "judge reply was not a JSON verdict: {}",
            excerpt(&text, 240)
        ));
    };
    let Some(score) = verdict["score"]
        .as_f64()
        .filter(|s| (0.0..=1.0).contains(s))
    else {
        return inconclusive(format!(
            "judge verdict has no valid 0..1 score: {}",
            excerpt(&verdict.to_string(), 240)
        ));
    };
    let equivalent = verdict["equivalent"].as_bool();
    let pass = score >= cfg.threshold && equivalent != Some(false);
    let mut v = base;
    v["status"] = json!(if pass { "pass" } else { "fail" });
    v["score"] = json!(score);
    v["equivalent"] = json!(equivalent);
    v["rationale"] = verdict["rationale"].clone();
    v["judge"] = meta;
    v
}

/// Compare one dry-run result against the expected output.
/// Verdict: pass only when the final output matches (exact for
/// deterministic, judge-pass for semantic) and nothing required
/// is mocked/not-proven; fail on a proven mismatch; inconclusive
/// when proof is missing (mocks, no judge, judge failure, no
/// expected output).
#[allow(clippy::too_many_arguments)]
async fn compare_dry_run(
    st: &AppState,
    owner_id: &str,
    conversation_id: &str,
    proposal: &Value,
    dry: &Value,
    expected: &Value,
    judge_cfg: &JudgeConfig,
) -> Value {
    let mut reasons: Vec<String> = Vec::new();
    let mut next_actions: Vec<String> = Vec::new();
    let mut not_proven: Vec<String> = Vec::new();
    let mut any_fail = false;
    let dry_status = dry["status"].as_str().unwrap_or("unknown");
    if dry_status != "completed" {
        let msg = dry["failure"]["message"]
            .as_str()
            .unwrap_or("dry run did not complete");
        return json!({
            "schema_version": EQUIVALENCE_SCHEMA,
            "verdict": if dry_status == "cancelled" { "inconclusive" } else { "fail" },
            "dry_run_id": dry["id"],
            "pinned_input_hash": dry["pinned_input_hash"],
            "final": {"kind": "none", "status": "fail",
                      "detail": format!("dry run {dry_status}: {msg}")},
            "transitions": [],
            "mocked_transitions": dry["mocked_transitions"],
            "not_proven": [],
            "reasons": [format!("dry run {dry_status}: {msg}")],
            "next_actions": ["repair the failing transition or publish manually after review"],
        });
    }
    let definition = &proposal["definition_json"];
    let handler_of = |key: &str| -> String {
        definition["transitions"]
            .as_array()
            .and_then(|ts| ts.iter().find(|t| t["key"].as_str() == Some(key)))
            .and_then(|t| t["handler_key"].as_str().map(str::to_string))
            .unwrap_or_default()
    };
    let mut transition_reports = Vec::new();
    let mut executed_agent = false;
    for t in dry["transitions"].as_array().cloned().unwrap_or_default() {
        let key = t["transition_key"].as_str().unwrap_or_default().to_string();
        let handler = t["handler_key"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| handler_of(&key));
        let is_agent = matches!(
            handler.as_str(),
            "raxor.agent_task" | "raxor.subagent_dispatch"
        );
        let mocked = t["mocked"] == json!(true);
        let mut report = json!({
            "transition_key": key,
            "handler_key": handler,
            "mocked": mocked,
            "recorded": t["recorded"],
            "effect_class": t["effect_class"],
        });
        if mocked {
            report["status"] = json!("mocked_not_proven");
            report["detail"] = json!(if t["recorded"] == json!(true) {
                "recorded source-chat output replayed in the dry run; \
                 wiring is shown but execution is NOT proven"
            } else {
                "mocked in the dry run; execution is NOT proven"
            });
            not_proven.push(key.clone());
            reasons.push(format!(
                "transition {key} was mocked/recorded in the dry run — not proven"
            ));
        } else if t["status"].as_str() != Some("completed") {
            report["status"] = json!("fail");
            report["detail"] = json!(format!(
                "transition {} ended {}",
                key,
                t["status"].as_str().unwrap_or("unknown")
            ));
            any_fail = true;
            reasons.push(report["detail"].as_str().unwrap_or_default().to_string());
        } else if is_agent {
            executed_agent = true;
            if let Some(exp) = expected["per_transition"].get(&key) {
                let expected_text = text_of(exp).unwrap_or_else(|| exp.to_string());
                let actual_text = text_of(&t["output"])
                    .unwrap_or_else(|| strip_anchors(&t["output"]).to_string());
                let judged = judge_compare(
                    st,
                    owner_id,
                    conversation_id,
                    judge_cfg,
                    &format!("agent transition {key}"),
                    &expected_text,
                    &actual_text,
                )
                .await;
                report["compare"] = judged.clone();
                report["status"] = judged["status"].clone();
                match judged["status"].as_str() {
                    Some("fail") => {
                        any_fail = true;
                        reasons.push(format!(
                            "agent transition {key} judged not equivalent (score {})",
                            judged["score"]
                        ));
                    }
                    Some("inconclusive") => {
                        not_proven.push(key.clone());
                        reasons.push(format!(
                            "agent transition {key} equivalence inconclusive: {}",
                            judged["rationale"].as_str().unwrap_or("")
                        ));
                    }
                    _ => {}
                }
            } else {
                report["status"] = json!("executed_semantic_final_compare");
                report["detail"] = json!(
                    "agent transition executed in the sandbox; semantic \
                     equivalence is judged on the final output"
                );
            }
        } else if let Some(exp) = expected["per_transition"].get(&key) {
            let (pass, detail) = exact_compare(exp, &t["output"]);
            report["status"] = json!(if pass { "pass" } else { "fail" });
            report["compare"] = json!({"kind": "exact", "detail": detail});
            if !pass {
                any_fail = true;
                reasons.push(format!("transition {key}: {detail}"));
            }
        } else {
            report["status"] = json!("executed_no_expected");
            report["detail"] = json!(
                "deterministic transition executed in the sandbox; no \
                 per-transition expected output captured, final output \
                 is the exact-compare gate"
            );
        }
        transition_reports.push(report);
    }

    // Final output compare.
    let final_output = &dry["final_output"];
    let expected_final: Option<Value> = if !expected["final_output"].is_null() {
        Some(expected["final_output"].clone())
    } else {
        expected["final_text"]
            .as_str()
            .filter(|t| !t.trim().is_empty())
            .map(|t| json!(t))
    };
    let mocked_final = final_output["_dry_run"]["mocked"] == json!(true)
        || text_of(final_output)
            .map(|t| t.starts_with("[dry-run mock]"))
            .unwrap_or(false);
    let final_report = if mocked_final {
        not_proven.push("final_output".into());
        reasons.push("final output came from a mocked transition — not proven".into());
        json!({"kind": "mocked", "status": "mocked_not_proven",
               "detail": "final output is a dry-run mock/recorded replay"})
    } else if expected_final.is_none() {
        not_proven.push("final_output".into());
        reasons.push(
            "no expected output captured from the source scope and no \
             explicit expected_output override — nothing to prove against"
                .into(),
        );
        next_actions.push(
            "pass expected_output/expected_text, or convert a scope with \
             a final assistant answer"
                .into(),
        );
        json!({"kind": "none", "status": "inconclusive",
               "detail": "no expected output"})
    } else {
        let exp = expected_final.unwrap();
        if executed_agent {
            let expected_text = text_of(&exp).unwrap_or_else(|| exp.to_string());
            let actual_text =
                text_of(final_output).unwrap_or_else(|| strip_anchors(final_output).to_string());
            let mut judged = judge_compare(
                st,
                owner_id,
                conversation_id,
                judge_cfg,
                "the final output",
                &expected_text,
                &actual_text,
            )
            .await;
            judged["expected_excerpt"] = json!(excerpt(&expected_text, 500));
            judged["actual_excerpt"] = json!(excerpt(&actual_text, 500));
            match judged["status"].as_str() {
                Some("fail") => {
                    any_fail = true;
                    reasons.push(format!(
                        "final output judged not equivalent (score {} < threshold {}): {}",
                        judged["score"],
                        judge_cfg.threshold,
                        judged["rationale"].as_str().unwrap_or("")
                    ));
                }
                Some("inconclusive") => {
                    not_proven.push("final_output".into());
                    reasons.push(format!(
                        "final output equivalence inconclusive: {}",
                        judged["rationale"].as_str().unwrap_or("")
                    ));
                    next_actions
                        .push("designate a working direct-LLM judge profile and re-run".into());
                }
                _ => {}
            }
            judged
        } else {
            let (pass, detail) = exact_compare(&exp, final_output);
            if !pass {
                any_fail = true;
                reasons.push(format!("final output: {detail}"));
            }
            json!({
                "kind": "exact",
                "status": if pass { "pass" } else { "fail" },
                "detail": detail,
                "expected_excerpt": excerpt(
                    &text_of(&exp).unwrap_or_else(|| exp.to_string()), 500),
                "actual_excerpt": excerpt(
                    &text_of(final_output)
                        .unwrap_or_else(|| strip_anchors(final_output).to_string()), 500),
            })
        }
    };
    if !not_proven.is_empty() {
        next_actions.push(
            "mocked/not-proven steps block autonomous publish: re-run with \
             agent_task_policy=readonly and a direct-LLM profile so agent \
             steps execute in the sandbox, or publish manually after review"
                .into(),
        );
    }
    if any_fail {
        next_actions.push(
            "repair the mismatch (designate a reviser profile) or publish \
             manually after review"
                .into(),
        );
    }
    let verdict = if any_fail {
        "fail"
    } else if !not_proven.is_empty() || final_report["status"] != "pass" {
        "inconclusive"
    } else {
        "pass"
    };
    if verdict == "pass" {
        reasons.push(
            "dry-run output equivalent to the source chat output; \
             nothing required was mocked"
                .into(),
        );
    }
    json!({
        "schema_version": EQUIVALENCE_SCHEMA,
        "verdict": verdict,
        "dry_run_id": dry["id"],
        "pinned_input_hash": dry["pinned_input_hash"],
        "final": final_report,
        "transitions": transition_reports,
        "mocked_transitions": dry["mocked_transitions"],
        "not_proven": not_proven,
        "reasons": reasons,
        "next_actions": next_actions,
    })
}

// ---------- repair ----------

/// Deterministic repairs tried before any LLM reviser:
/// - required string params with no default and no supplied value
///   get the source prompt as default (the conversion's own
///   prompt parameter shape);
/// - agent_task transitions pointing at a missing/ACP profile
///   under the readonly policy are repointed at the designated
///   direct-LLM profile so they can execute in the sandbox.
///
/// Returns (revised definition, change descriptions).
pub fn deterministic_repair(
    definition: &Value,
    supplied_params: &Value,
    prompt_text: &str,
    agent_policy: &str,
    designated_profile: Option<&str>,
) -> Option<(Value, Vec<String>)> {
    let mut def = definition.clone();
    let mut changes = Vec::new();
    if let Some(params) = def["params"].as_array_mut() {
        for param in params.iter_mut() {
            let name = param["name"].as_str().unwrap_or_default().to_string();
            let required = param["required"] == json!(true);
            let has_default = !param["default"].is_null();
            let supplied = supplied_params.get(&name).is_some_and(|v| !v.is_null());
            if required
                && !has_default
                && !supplied
                && param["type"].as_str() == Some("string")
                && !prompt_text.trim().is_empty()
            {
                param["default"] = json!(prompt_text);
                changes.push(format!(
                    "param {name}: required with no default — set default \
                     to the source prompt"
                ));
            }
        }
    }
    if agent_policy == "readonly" {
        if let Some(profile_id) = designated_profile {
            if let Some(transitions) = def["transitions"].as_array_mut() {
                for t in transitions.iter_mut() {
                    if t["handler_key"].as_str() == Some("raxor.agent_task") {
                        let current = t["args"]["profile_id"].as_str().unwrap_or("");
                        if current.is_empty() || current == "default" {
                            if !t["args"].is_object() {
                                t["args"] = json!({});
                            }
                            t["args"]["profile_id"] = json!(profile_id);
                            changes.push(format!(
                                "transition {}: agent_task profile_id set to \
                                 designated direct-LLM profile {profile_id} so \
                                 it can execute under the readonly dry-run policy",
                                t["key"].as_str().unwrap_or("?")
                            ));
                        }
                    }
                }
            }
        }
    }
    if changes.is_empty() {
        None
    } else {
        Some((def, changes))
    }
}

/// Build the llm_draft for a revised definition, carrying the
/// proposal's classification provenance forward. Effect classes
/// are taken from the current classifications (never downgraded);
/// a reviser-supplied provenance claiming a safer class is
/// corrected deterministically and the correction recorded.
fn draft_for_revision(
    proposal: &Value,
    definition: Value,
    reviser_provenance: Option<&Value>,
) -> (Value, Vec<String>) {
    let mut corrections = Vec::new();
    let current: HashMap<String, Value> = proposal["classifications_json"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|c| {
                    c["transition_key"]
                        .as_str()
                        .map(|k| (k.to_string(), c.clone()))
                })
                .collect()
        })
        .unwrap_or_default();
    let rank = |e: &str| match e {
        "pure" => 0,
        "local_idempotent" => 1,
        _ => 2,
    };
    let claimed: HashMap<String, Value> = reviser_provenance
        .and_then(|p| p.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|c| {
                    c["transition_key"]
                        .as_str()
                        .map(|k| (k.to_string(), c.clone()))
                })
                .collect()
        })
        .unwrap_or_default();
    let mut provenance = Vec::new();
    if let Some(transitions) = definition["transitions"].as_array() {
        for t in transitions {
            let key = t["key"].as_str().unwrap_or_default();
            let mut entry = json!({"transition_key": key});
            if let Some(c) = current.get(key) {
                entry["source_refs"] = c["source_refs"].clone();
                if let Some(effect) = c["effect_class"].as_str() {
                    entry["effect_class"] = json!(effect);
                }
                if let Some(policy) = c["idempotency_policy"].as_str() {
                    entry["idempotency_policy"] = json!(policy);
                }
            }
            if let Some(claim) = claimed.get(key) {
                if let Some(refs) = claim["source_refs"].as_array() {
                    if entry["source_refs"].is_null() {
                        entry["source_refs"] = json!(refs);
                    }
                }
                if let Some(claimed_effect) = claim["effect_class"].as_str() {
                    let floor = entry["effect_class"].as_str().unwrap_or("pure");
                    if rank(claimed_effect) < rank(floor) {
                        corrections.push(format!(
                            "transition {key}: reviser claimed effect_class \
                             {claimed_effect}, corrected to {floor} \
                             (classifications never downgrade)"
                        ));
                    } else {
                        entry["effect_class"] = json!(claimed_effect);
                    }
                }
                if let Some(policy) = claim["idempotency_policy"].as_str() {
                    entry["idempotency_policy"] = json!(policy);
                }
            }
            provenance.push(entry);
        }
    }
    (
        json!({"definition": definition, "transition_provenance": provenance}),
        corrections,
    )
}

fn definition_diff(old: &Value, new: &Value) -> Value {
    let keys = |d: &Value| -> HashMap<String, Value> {
        d["transitions"]
            .as_array()
            .map(|ts| {
                ts.iter()
                    .filter_map(|t| t["key"].as_str().map(|k| (k.to_string(), t.clone())))
                    .collect()
            })
            .unwrap_or_default()
    };
    let (old_t, new_t) = (keys(old), keys(new));
    let mut changed = Vec::new();
    for (k, v) in &new_t {
        match old_t.get(k) {
            None => changed.push(json!({"transition_key": k, "change": "added"})),
            Some(prev) if canonical_json(prev) != canonical_json(v) => changed
                .push(json!({"transition_key": k, "change": "modified",
                                    "before": prev, "after": v})),
            _ => {}
        }
    }
    for k in old_t.keys() {
        if !new_t.contains_key(k) {
            changed.push(json!({"transition_key": k, "change": "removed"}));
        }
    }
    json!({
        "old_definition_hash": sha256_hex(canonical_json(old).as_bytes()),
        "new_definition_hash": sha256_hex(canonical_json(new).as_bytes()),
        "params_changed": canonical_json(&old["params"]) != canonical_json(&new["params"]),
        "places_changed": canonical_json(&old["places"]) != canonical_json(&new["places"]),
        "arcs_changed": canonical_json(&old["arcs"]) != canonical_json(&new["arcs"]),
        "transitions": changed,
    })
}

// ---------- record + chat projection ----------

fn view(row: &Value) -> Value {
    json!({
        "id": row["id"],
        "autonomous_id": row["id"],
        "type": "workflow_autonomous_conversion",
        "proposal_id": row["proposal_id"],
        "conversation_id": row["conversation_id"],
        "status": row["status"],
        "config": row["config_json"],
        "expected": row["expected_json"],
        "iterations": row["iterations_json"],
        "steps": row["steps_json"],
        "evidence": row["evidence_json"],
        "result": row["result_json"],
        "failure": row["failure_json"],
        "workflow_template_id": row["workflow_template_id"],
        "workflow_template_revision_id": row["workflow_template_revision_id"],
        "created_at": row["created_at"],
        "updated_at": row["updated_at"],
        "completed_at": row["completed_at"],
    })
}

async fn load_record(st: &AppState, id: &str) -> Option<Value> {
    fetch_one(
        &st.pool,
        "SELECT * FROM workflow_autonomous_conversions WHERE id = ?",
        &[json!(id)],
    )
    .await
    .ok()
    .flatten()
}

/// Chat-mapped progress: one assistant message whose tool-call
/// parts are the loop steps (convert / dry-run / compare / repair
/// / publish), updated as the loop progresses. Assistant-only on
/// purpose: a synthetic user message would become the latest
/// prompt unit and pollute future conversions of this chat.
async fn sync_chat(st: &AppState, record: &Value) {
    let id = record["id"].as_str().unwrap_or_default();
    let conversation_id = record["conversation_id"].clone();
    let steps = record["steps_json"].as_array().cloned().unwrap_or_default();
    let mut parts: Vec<Value> = steps
        .iter()
        .map(|step| {
            let mut part = json!({
                "type": "tool-call",
                "toolCallId": format!("auto-{id}-{}", step["step"].as_str().unwrap_or("step")),
                "toolName": format!("autonomous_conversion.{}",
                    step["step"].as_str().unwrap_or("step")),
                "args": {"title": step["title"], "status": step["status"]},
                "argsText": step["title"].as_str().unwrap_or_default(),
            });
            if let Some(result) = step.get("result").filter(|r| !r.is_null()) {
                part["result"] = result.clone();
            }
            if step["status"].as_str() == Some("failed") {
                part["isError"] = json!(true);
            }
            part
        })
        .collect();
    let status = record["status"].as_str().unwrap_or("running");
    let text = match status {
        "published" => format!(
            "Autonomous conversion published: dry-run output matched the \
             source chat (equivalence evidence in the revision provenance). {}",
            record["result_json"]["summary"]
                .as_str()
                .unwrap_or_default()
        ),
        "verified" => "Autonomous conversion verified: equivalence pass \
                       (publish not requested)."
            .to_string(),
        "failed" | "inconclusive" => format!(
            "Autonomous conversion {status} — proposal NOT published. {}",
            record["failure_json"]["message"]
                .as_str()
                .unwrap_or_default()
        ),
        _ => "Autonomous conversion running: convert → dry-run → compare \
              → repair → publish only on equivalence pass…"
            .to_string(),
    };
    parts.push(json!({"type": "text", "text": text}));
    let message_id = format!("auto-{id}-assistant");
    let now = now_rfc3339();
    let _ = crate::db::execute(
        &st.pool,
        "INSERT INTO messages (id,conversation_id,run_id,role,content_json,\
         parts_json,sequence,branch_id,created_at) \
         VALUES (?,?,?,'assistant',?,?,(SELECT COALESCE(MAX(sequence),0)+1 \
         FROM messages WHERE conversation_id=?),'main',?) \
         ON CONFLICT(id) DO UPDATE SET content_json=excluded.content_json, \
         parts_json=excluded.parts_json",
        &[
            json!(message_id),
            conversation_id.clone(),
            json!(id),
            json!(json!({"text": text}).to_string()),
            json!(Value::Array(parts).to_string()),
            conversation_id,
            json!(now),
        ],
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn save_progress(
    st: &AppState,
    id: &str,
    status: &str,
    steps: &[Value],
    iterations: &[Value],
    evidence: Option<&Value>,
    result: Option<&Value>,
    failure: Option<&Value>,
    template_id: Option<&str>,
    revision_id: Option<&str>,
) {
    let terminal = matches!(status, "published" | "verified" | "failed" | "inconclusive");
    let _ = crate::db::execute(
        &st.pool,
        "UPDATE workflow_autonomous_conversions SET status = ?, \
         steps_json = ?, iterations_json = ?, \
         evidence_json = COALESCE(?, evidence_json), \
         result_json = COALESCE(?, result_json), \
         failure_json = COALESCE(?, failure_json), \
         workflow_template_id = COALESCE(?, workflow_template_id), \
         workflow_template_revision_id = COALESCE(?, workflow_template_revision_id), \
         updated_at = ?, completed_at = CASE WHEN ? THEN ? ELSE completed_at END \
         WHERE id = ?",
        &[
            json!(status),
            json!(Value::Array(steps.to_vec()).to_string()),
            json!(Value::Array(iterations.to_vec()).to_string()),
            evidence
                .map(|v| json!(v.to_string()))
                .unwrap_or(Value::Null),
            result.map(|v| json!(v.to_string())).unwrap_or(Value::Null),
            failure.map(|v| json!(v.to_string())).unwrap_or(Value::Null),
            template_id.map(|t| json!(t)).unwrap_or(Value::Null),
            revision_id.map(|t| json!(t)).unwrap_or(Value::Null),
            json!(now_rfc3339()),
            json!(if terminal { 1 } else { 0 }),
            json!(now_rfc3339()),
            json!(id),
        ],
    )
    .await;
    if let Some(record) = load_record(st, id).await {
        sync_chat(st, &record).await;
    }
}

fn set_step(steps: &mut Vec<Value>, step: &str, title: &str, status: &str, result: Value) {
    if let Some(existing) = steps.iter_mut().find(|s| s["step"].as_str() == Some(step)) {
        existing["title"] = json!(title);
        existing["status"] = json!(status);
        existing["result"] = result;
        existing["updated_at"] = json!(now_rfc3339());
    } else {
        steps.push(json!({
            "step": step, "title": title, "status": status,
            "result": result, "updated_at": now_rfc3339(),
        }));
    }
}

// ---------- the loop ----------

struct LoopConfig {
    max_repairs: u64,
    judge: JudgeConfig,
    reviser_profile_id: Option<String>,
    agent_policy: String,
    params: Value,
    workspace_id: Option<String>,
    worktree_id: Option<String>,
    publish: bool,
    acknowledge_review_flags: bool,
    dry_run_timeout: Duration,
    /// RSI R3 held-out variant inputs: dry-run + compared after
    /// the primary pass; every variant must pass to publish.
    /// Required (>= 1) for enhancement proposals.
    held_out_variants: Vec<Value>,
}

fn parse_config(body: &Value) -> Result<LoopConfig, ApiError> {
    let max_repairs = body["max_iterations"]
        .as_u64()
        .or_else(|| body["max_repairs"].as_u64())
        .unwrap_or(DEFAULT_MAX_REPAIRS);
    if max_repairs > MAX_REPAIRS_CAP {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!("max_iterations is capped at {MAX_REPAIRS_CAP} repair iterations"),
        ));
    }
    let threshold = body["judge_threshold"]
        .as_f64()
        .unwrap_or(DEFAULT_JUDGE_THRESHOLD);
    if !(0.0..=1.0).contains(&threshold) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "judge_threshold must be between 0 and 1",
        ));
    }
    let agent_policy = body["agent_task_policy"]
        .as_str()
        .unwrap_or("mock")
        .to_string();
    if !matches!(agent_policy.as_str(), "mock" | "readonly") {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "agent_task_policy must be mock|readonly",
        ));
    }
    let params = body.get("params").cloned().unwrap_or_else(|| json!({}));
    if !params.is_object() {
        return Err(err(StatusCode::BAD_REQUEST, "params must be an object"));
    }
    let profile = body["profile_id"].as_str().map(str::to_string);
    let held_out_variants = parse_held_out_variants(body)?;
    Ok(LoopConfig {
        max_repairs,
        judge: JudgeConfig {
            profile_id: body["judge_profile_id"]
                .as_str()
                .map(str::to_string)
                .or_else(|| profile.clone()),
            threshold,
        },
        reviser_profile_id: body["reviser_profile_id"]
            .as_str()
            .map(str::to_string)
            .or(profile),
        agent_policy,
        params,
        workspace_id: body["workspace_id"].as_str().map(str::to_string),
        worktree_id: body["worktree_id"].as_str().map(str::to_string),
        publish: body["publish"].as_bool().unwrap_or(true),
        acknowledge_review_flags: body["acknowledge_review_flags"].as_bool().unwrap_or(false),
        dry_run_timeout: Duration::from_secs(
            body["dry_run_timeout_secs"]
                .as_u64()
                .unwrap_or(300)
                .clamp(10, 900),
        ),
        held_out_variants,
    })
}

/// Validate `held_out_variants`: [{name?, params (object),
/// expected_output? | expected_text? | expected_transitions?}].
/// A variant without an expected output proves nothing and is
/// rejected; cap 5 so the loop stays bounded.
fn parse_held_out_variants(body: &Value) -> Result<Vec<Value>, ApiError> {
    let Some(raw) = body.get("held_out_variants").filter(|v| !v.is_null()) else {
        return Ok(vec![]);
    };
    let items = raw.as_array().ok_or_else(|| {
        err(
            StatusCode::BAD_REQUEST,
            "held_out_variants must be an array",
        )
    })?;
    if items.len() > 5 {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "held_out_variants is capped at 5 variant inputs",
        ));
    }
    let mut out = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let params = item.get("params").cloned().unwrap_or_else(|| json!({}));
        if !params.is_object() {
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!("held_out_variants[{i}].params must be an object"),
            ));
        }
        let has_expected = item.get("expected_output").is_some_and(|v| !v.is_null())
            || item["expected_text"]
                .as_str()
                .is_some_and(|t| !t.is_empty())
            || item["expected_transitions"].is_object();
        if !has_expected {
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!(
                    "held_out_variants[{i}] needs expected_output,                      expected_text, or expected_transitions — a variant                      without an expected output proves nothing"
                ),
            ));
        }
        out.push(json!({
            "name": item["name"].as_str()
                .filter(|n| !n.trim().is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("variant-{}", i + 1)),
            "params": params,
            "expected_output": item.get("expected_output").cloned().unwrap_or(Value::Null),
            "expected_text": item.get("expected_text").cloned().unwrap_or(Value::Null),
            "expected_transitions": item.get("expected_transitions")
                .cloned().unwrap_or_else(|| json!({})),
        }));
    }
    Ok(out)
}

/// Dry-run one held-out variant and compare it with the same
/// equivalence checker as the primary input.
#[allow(clippy::too_many_arguments)]
async fn run_held_out_variant(
    st: &AppState,
    owner_id: &str,
    conversation_id: &str,
    proposal: &Value,
    cfg: &LoopConfig,
    variant: &Value,
) -> Value {
    let name = variant["name"].as_str().unwrap_or("variant").to_string();
    let mut dry_body = json!({
        "proposal_id": proposal["id"],
        "params": variant["params"],
        "agent_task_policy": cfg.agent_policy,
    });
    if let Some(ws) = &cfg.workspace_id {
        dry_body["workspace_id"] = json!(ws);
    }
    if let Some(wt) = &cfg.worktree_id {
        dry_body["worktree_id"] = json!(wt);
    }
    let dry_view = match crate::dry_run::create_dry_run_inner(
        st.clone(),
        owner_id.to_string(),
        dry_body,
        None,
    )
    .await
    {
        Ok((_, created)) => {
            let dry_id = created["id"].as_str().unwrap_or_default().to_string();
            wait_dry_terminal(st, &dry_id, cfg.dry_run_timeout).await
        }
        Err(e) => {
            return json!({
                "name": name, "verdict": "fail",
                "reasons": [format!("held-out variant dry run could not start: {}", e.1)],
            });
        }
    };
    let Some(dry) = dry_view else {
        return json!({
            "name": name, "verdict": "inconclusive",
            "reasons": ["held-out variant dry run record vanished"],
        });
    };
    let mut expected = json!({
        "schema_version": "raxor.workflow-expected-output.v1",
        "source": "held_out_variant",
        "final_text": variant["expected_text"],
        "per_transition": variant["expected_transitions"],
    });
    if !variant["expected_output"].is_null() {
        expected["final_output"] = variant["expected_output"].clone();
    }
    let report = compare_dry_run(
        st,
        owner_id,
        conversation_id,
        proposal,
        &dry,
        &expected,
        &cfg.judge,
    )
    .await;
    json!({
        "name": name,
        "params": variant["params"],
        "dry_run_id": dry["id"],
        "pinned_input_hash": dry["pinned_input_hash"],
        "verdict": report["verdict"],
        "compare": report,
        "reasons": report["reasons"],
    })
}

async fn wait_dry_terminal(st: &AppState, dry_id: &str, timeout: Duration) -> Option<Value> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let row = fetch_one(
            &st.pool,
            "SELECT * FROM workflow_dry_runs WHERE id = ?",
            &[json!(dry_id)],
        )
        .await
        .ok()
        .flatten()?;
        if matches!(
            row["status"].as_str(),
            Some("completed" | "failed" | "cancelled")
        ) {
            return Some(crate::dry_run::dry_view(st, &row).await);
        }
        if std::time::Instant::now() >= deadline {
            return Some(crate::dry_run::dry_view(st, &row).await);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn run_loop(st: AppState, owner_id: String, autonomous_id: String, body: Value) {
    let Some(record) = load_record(&st, &autonomous_id).await else {
        return;
    };
    let proposal_id = record["proposal_id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let conversation_id = record["conversation_id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let expected = record["expected_json"].clone();
    let cfg = match parse_config(&body) {
        Ok(c) => c,
        Err(e) => {
            save_progress(
                &st,
                &autonomous_id,
                "failed",
                &[],
                &[],
                None,
                None,
                Some(&json!({"message": e.1})),
                None,
                None,
            )
            .await;
            return;
        }
    };
    let mut steps: Vec<Value> = Vec::new();
    let mut iterations: Vec<Value> = Vec::new();
    let mut proposal = match owned_proposal(&st, &owner_id, &proposal_id).await {
        Ok(p) => p,
        Err(e) => {
            save_progress(
                &st,
                &autonomous_id,
                "failed",
                &steps,
                &iterations,
                None,
                None,
                Some(&json!({"message": e.1})),
                None,
                None,
            )
            .await;
            return;
        }
    };
    set_step(
        &mut steps,
        "convert",
        &format!(
            "Convert: proposal {} ({})",
            proposal["name"].as_str().unwrap_or("workflow"),
            proposal["status"].as_str().unwrap_or("?")
        ),
        if proposal["status"].as_str() == Some("validated") {
            "completed"
        } else {
            "failed"
        },
        json!({
            "proposal_id": proposal_id,
            "status": proposal["status"],
            "definition_hash": proposal["definition_hash"],
            "source_hash": proposal["source_hash"],
            "expected_source": expected["source"],
            "expected_hash": expected["expected_hash"],
        }),
    );
    if proposal["status"].as_str() != Some("validated") {
        let message = format!(
            "proposal is {}; autonomous conversion needs a validated \
             proposal (validation errors: {})",
            proposal["status"].as_str().unwrap_or("unknown"),
            proposal["validation_errors_json"]
        );
        save_progress(
            &st, &autonomous_id, "failed", &steps, &iterations, None, None,
            Some(&json!({
                "message": message,
                "reasons": [message],
                "next_actions": ["fix the proposal in the conversion inspector, then re-run autonomous conversion"],
            })),
            None, None,
        )
        .await;
        return;
    }
    save_progress(
        &st,
        &autonomous_id,
        "running",
        &steps,
        &iterations,
        None,
        None,
        None,
        None,
        None,
    )
    .await;

    let mut final_verdict = "inconclusive".to_string();
    let mut final_report = json!({});
    let mut held_out_results: Vec<Value> = Vec::new();
    for attempt in 0..=cfg.max_repairs {
        // --- dry-run the same pinned input ---
        set_step(
            &mut steps,
            "dry_run",
            &format!("Dry-run in sandbox (attempt {})", attempt + 1),
            "running",
            json!({"attempt": attempt, "agent_task_policy": cfg.agent_policy}),
        );
        save_progress(
            &st,
            &autonomous_id,
            "running",
            &steps,
            &iterations,
            None,
            None,
            None,
            None,
            None,
        )
        .await;
        let mut dry_body = json!({
            "proposal_id": proposal_id,
            "params": cfg.params,
            "agent_task_policy": cfg.agent_policy,
        });
        if let Some(ws) = &cfg.workspace_id {
            dry_body["workspace_id"] = json!(ws);
        }
        if let Some(wt) = &cfg.worktree_id {
            dry_body["worktree_id"] = json!(wt);
        }
        let dry_result =
            crate::dry_run::create_dry_run_inner(st.clone(), owner_id.clone(), dry_body, None)
                .await;
        let (dry_view, dry_error) = match dry_result {
            Ok((_, created)) => {
                let dry_id = created["id"].as_str().unwrap_or_default().to_string();
                match wait_dry_terminal(&st, &dry_id, cfg.dry_run_timeout).await {
                    Some(view) => (Some(view), None),
                    None => (None, Some("dry run record vanished".to_string())),
                }
            }
            Err(e) => (None, Some(e.1)),
        };
        let mut iteration = json!({
            "attempt": attempt,
            "definition_hash": proposal["definition_hash"],
            "started_at": now_rfc3339(),
        });
        let report = if let Some(dry) = &dry_view {
            iteration["dry_run_id"] = dry["id"].clone();
            iteration["workflow_run_id"] = dry["workflow_run_id"].clone();
            iteration["pinned_input_hash"] = dry["pinned_input_hash"].clone();
            iteration["dry_run_status"] = dry["status"].clone();
            iteration["mocked_transitions"] = dry["mocked_transitions"].clone();
            set_step(
                &mut steps,
                "dry_run",
                &format!(
                    "Dry-run {} (attempt {})",
                    dry["status"].as_str().unwrap_or("?"),
                    attempt + 1
                ),
                if dry["status"].as_str() == Some("completed") {
                    "completed"
                } else {
                    "failed"
                },
                json!({
                    "dry_run_id": dry["id"],
                    "pinned_input_hash": dry["pinned_input_hash"],
                    "mocked_transitions": dry["mocked_transitions"],
                    "failure": dry["failure"],
                }),
            );
            set_step(
                &mut steps,
                "compare",
                &format!("Compare with source chat (attempt {})", attempt + 1),
                "running",
                json!({"attempt": attempt}),
            );
            save_progress(
                &st,
                &autonomous_id,
                "running",
                &steps,
                &iterations,
                None,
                None,
                None,
                None,
                None,
            )
            .await;
            compare_dry_run(
                &st,
                &owner_id,
                &conversation_id,
                &proposal,
                dry,
                &expected,
                &cfg.judge,
            )
            .await
        } else {
            let message = dry_error.clone().unwrap_or_default();
            iteration["dry_run_error"] = json!(message);
            set_step(
                &mut steps,
                "dry_run",
                &format!("Dry-run failed to start (attempt {})", attempt + 1),
                "failed",
                json!({"error": message}),
            );
            json!({
                "schema_version": EQUIVALENCE_SCHEMA,
                "verdict": "fail",
                "final": {"kind": "none", "status": "fail",
                          "detail": format!("dry run could not start: {message}")},
                "transitions": [],
                "mocked_transitions": [],
                "not_proven": [],
                "reasons": [format!("dry run could not start: {message}")],
                "next_actions": ["fix the dry-run input (params/workspace) or publish manually after review"],
            })
        };
        iteration["compare"] = report.clone();
        final_verdict = report["verdict"]
            .as_str()
            .unwrap_or("inconclusive")
            .to_string();
        final_report = report.clone();
        set_step(
            &mut steps,
            "compare",
            &format!("Compare: {} (attempt {})", final_verdict, attempt + 1),
            match final_verdict.as_str() {
                "pass" => "completed",
                "fail" => "failed",
                _ => "completed",
            },
            json!({
                "verdict": final_verdict,
                "final": report["final"],
                "not_proven": report["not_proven"],
                "reasons": report["reasons"],
            }),
        );
        iterations.push(iteration.clone());
        save_progress(
            &st,
            &autonomous_id,
            "running",
            &steps,
            &iterations,
            None,
            None,
            None,
            None,
            None,
        )
        .await;

        if final_verdict == "pass" && !cfg.held_out_variants.is_empty() {
            // RSI R3: held-out variant inputs must also pass —
            // the repair loop cannot overfit the pinned input.
            set_step(
                &mut steps,
                "held_out",
                &format!(
                    "Held-out variants ({} input(s))",
                    cfg.held_out_variants.len()
                ),
                "running",
                json!({"attempt": attempt}),
            );
            save_progress(
                &st,
                &autonomous_id,
                "running",
                &steps,
                &iterations,
                None,
                None,
                None,
                None,
                None,
            )
            .await;
            held_out_results = Vec::new();
            for variant in &cfg.held_out_variants {
                held_out_results.push(
                    run_held_out_variant(
                        &st,
                        &owner_id,
                        &conversation_id,
                        &proposal,
                        &cfg,
                        variant,
                    )
                    .await,
                );
            }
            let all_pass = held_out_results.iter().all(|v| v["verdict"] == "pass");
            set_step(
                &mut steps,
                "held_out",
                &format!(
                    "Held-out variants: {}",
                    if all_pass { "all pass" } else { "not all pass" }
                ),
                if all_pass { "completed" } else { "failed" },
                json!({"variants": held_out_results}),
            );
            if let Some(last) = iterations.last_mut() {
                last["held_out_variants"] = json!(held_out_results);
            }
            save_progress(
                &st,
                &autonomous_id,
                "running",
                &steps,
                &iterations,
                None,
                None,
                None,
                None,
                None,
            )
            .await;
            if !all_pass {
                let any_fail = held_out_results.iter().any(|v| v["verdict"] == "fail");
                final_verdict = if any_fail { "fail" } else { "inconclusive" }.into();
                let reasons: Vec<Value> = held_out_results
                    .iter()
                    .filter(|v| v["verdict"] != "pass")
                    .flat_map(|v| {
                        v["reasons"]
                            .as_array()
                            .cloned()
                            .unwrap_or_default()
                            .into_iter()
                            .map(|r| {
                                json!(format!(
                                    "held-out variant {}: {}",
                                    v["name"].as_str().unwrap_or("?"),
                                    r.as_str().unwrap_or("")
                                ))
                            })
                            .collect::<Vec<_>>()
                    })
                    .collect();
                final_report = json!({
                    "schema_version": EQUIVALENCE_SCHEMA,
                    "verdict": final_verdict,
                    "held_out_variants": held_out_results,
                    "reasons": reasons,
                    "next_actions": [
                        "repair so held-out inputs also reproduce their                          expected output, or revise the variant expectations"],
                });
            }
        }
        if final_verdict == "pass" {
            break;
        }
        if attempt >= cfg.max_repairs {
            break;
        }
        // --- repair (bounded) ---
        set_step(
            &mut steps,
            "repair",
            &format!("Repair (iteration {} of {})", attempt + 1, cfg.max_repairs),
            "running",
            json!({"attempt": attempt}),
        );
        save_progress(
            &st,
            &autonomous_id,
            "running",
            &steps,
            &iterations,
            None,
            None,
            None,
            None,
            None,
        )
        .await;
        let repair = repair_once(
            &st,
            &owner_id,
            &conversation_id,
            &autonomous_id,
            &proposal,
            &expected,
            &report,
            dry_view.as_ref(),
            &cfg,
        )
        .await;
        let last = iterations.last_mut().unwrap();
        last["repair"] = repair.clone();
        match repair["outcome"].as_str() {
            Some("revised") => {
                set_step(
                    &mut steps,
                    "repair",
                    &format!(
                        "Repair applied: {} (iteration {})",
                        repair["method"].as_str().unwrap_or("revised"),
                        attempt + 1
                    ),
                    "completed",
                    repair.clone(),
                );
                match owned_proposal(&st, &owner_id, &proposal_id).await {
                    Ok(p) => proposal = p,
                    Err(e) => {
                        final_verdict = "inconclusive".into();
                        final_report["reasons"] = json!([e.1]);
                        break;
                    }
                }
                if proposal["status"].as_str() != Some("validated") {
                    final_verdict = "fail".into();
                    final_report = json!({
                        "verdict": "fail",
                        "reasons": [format!(
                            "repair left the proposal {}; validation errors: {}",
                            proposal["status"].as_str().unwrap_or("?"),
                            proposal["validation_errors_json"])],
                        "next_actions": ["review the revised proposal in the inspector"],
                    });
                    save_progress(
                        &st,
                        &autonomous_id,
                        "running",
                        &steps,
                        &iterations,
                        None,
                        None,
                        None,
                        None,
                        None,
                    )
                    .await;
                    break;
                }
            }
            _ => {
                // No repair / blocked (e.g. script draft needs
                // review+commit+pin): stop, unpublished, with the
                // blocker as the reason.
                set_step(
                    &mut steps,
                    "repair",
                    &format!("Repair blocked (iteration {})", attempt + 1),
                    "failed",
                    repair.clone(),
                );
                if final_verdict == "pass" {
                    final_verdict = "inconclusive".into();
                }
                let mut reasons = final_report["reasons"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                if let Some(blocker) = repair["blocker"].as_str() {
                    reasons.push(json!(blocker));
                }
                final_report["reasons"] = json!(reasons);
                let mut actions = final_report["next_actions"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                if let Some(action) = repair["next_action"].as_str() {
                    actions.push(json!(action));
                }
                final_report["next_actions"] = json!(actions);
                break;
            }
        }
        save_progress(
            &st,
            &autonomous_id,
            "running",
            &steps,
            &iterations,
            None,
            None,
            None,
            None,
            None,
        )
        .await;
    }

    // --- publish gate ---
    let evidence = json!({
        "schema_version": EVIDENCE_SCHEMA,
        "autonomous_id": autonomous_id,
        "proposal_id": proposal_id,
        "conversation_id": conversation_id,
        "definition_hash": proposal["definition_hash"],
        "source_hash": proposal["source_hash"],
        "expected_hash": expected["expected_hash"],
        "expected_source": expected["source"],
        "verdict": final_verdict,
        "attempts": iterations.len(),
        "max_repair_iterations": cfg.max_repairs,
        "dry_run_ids": iterations.iter()
            .filter_map(|i| i["dry_run_id"].as_str().map(str::to_string))
            .collect::<Vec<_>>(),
        "pinned_input_hashes": iterations.iter()
            .filter_map(|i| i["pinned_input_hash"].as_str().map(str::to_string))
            .collect::<Vec<_>>(),
        "compare": final_report,
        "judge": {
            "profile_id": cfg.judge.profile_id,
            "threshold": cfg.judge.threshold,
        },
        "agent_task_policy": cfg.agent_policy,
        "mocked_transitions": final_report["mocked_transitions"],
        "mocks_caveat": "mocked/recorded dry-run steps are labelled \
            not proven and block autonomous publish; a pass means \
            every required step executed in the sandbox (or was \
            judge-compared after executing)",
        "repairs": iterations.iter()
            .filter_map(|i| i.get("repair").cloned())
            .collect::<Vec<_>>(),
        "held_out_variants": held_out_results,
        "held_out_pass": !held_out_results.is_empty()
            && held_out_results.iter().all(|v| v["verdict"] == "pass"),
        "proposal_kind": proposal["proposal_kind"],
        "target_template_id": proposal["target_template_id"],
    });
    if final_verdict == "pass" && cfg.publish {
        set_step(
            &mut steps,
            "publish",
            "Publish (equivalence pass)",
            "running",
            json!({}),
        );
        save_progress(
            &st,
            &autonomous_id,
            "running",
            &steps,
            &iterations,
            Some(&evidence),
            None,
            None,
            None,
            None,
        )
        .await;
        let mut publish_body = json!({
            "acknowledge_review_flags": cfg.acknowledge_review_flags,
        });
        if proposal["proposal_kind"] == "enhancement" {
            publish_body["template_id"] = proposal["target_template_id"].clone();
        }
        match publish_proposal_inner(
            &st,
            &owner_id,
            &proposal_id,
            &publish_body,
            Some(evidence.clone()),
        )
        .await
        {
            Ok(view) => {
                set_step(
                    &mut steps,
                    "publish",
                    "Published immutable revision",
                    "completed",
                    json!({
                        "workflow_template_id": view["workflow_template_id"],
                        "workflow_template_revision_id": view["workflow_template_revision_id"],
                    }),
                );
                let result = json!({
                    "verdict": "pass",
                    "published": true,
                    "summary": format!(
                        "Template {} revision {} ({} attempt(s), judge threshold {}).",
                        view["workflow_template_id"].as_str().unwrap_or("?"),
                        view["workflow_template_revision_id"].as_str().unwrap_or("?"),
                        iterations.len(),
                        cfg.judge.threshold,
                    ),
                    "proposal": view,
                });
                save_progress(
                    &st,
                    &autonomous_id,
                    "published",
                    &steps,
                    &iterations,
                    Some(&evidence),
                    Some(&result),
                    None,
                    view["workflow_template_id"].as_str(),
                    view["workflow_template_revision_id"].as_str(),
                )
                .await;
                return;
            }
            Err(e) => {
                set_step(
                    &mut steps,
                    "publish",
                    "Publish blocked",
                    "failed",
                    json!({"error": e.1}),
                );
                let failure = json!({
                    "message": format!(
                        "equivalence passed but publish was blocked: {}", e.1),
                    "reasons": [e.1],
                    "next_actions": [
                        "acknowledge review flags (acknowledge_review_flags) or publish manually in the inspector"],
                    "verdict": "pass",
                });
                save_progress(
                    &st,
                    &autonomous_id,
                    "inconclusive",
                    &steps,
                    &iterations,
                    Some(&evidence),
                    None,
                    Some(&failure),
                    None,
                    None,
                )
                .await;
                return;
            }
        }
    }
    if final_verdict == "pass" {
        set_step(
            &mut steps,
            "publish",
            "Publish skipped (verify only)",
            "completed",
            json!({"publish": false}),
        );
        let result = json!({
            "verdict": "pass", "published": false,
            "summary": "Equivalence pass; publish was not requested.",
        });
        save_progress(
            &st,
            &autonomous_id,
            "verified",
            &steps,
            &iterations,
            Some(&evidence),
            Some(&result),
            None,
            None,
            None,
        )
        .await;
        return;
    }
    set_step(
        &mut steps,
        "publish",
        "Not published (no equivalence pass)",
        "failed",
        json!({"verdict": final_verdict}),
    );
    let reasons = final_report["reasons"].clone();
    let failure = json!({
        "message": format!(
            "autonomous conversion {final_verdict} after {} attempt(s); \
             proposal left unpublished. {}",
            iterations.len(),
            reasons
                .as_array()
                .map(|r| r.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join("; "))
                .unwrap_or_default()
        ),
        "verdict": final_verdict,
        "reasons": reasons,
        "next_actions": final_report["next_actions"],
    });
    save_progress(
        &st,
        &autonomous_id,
        if final_verdict == "fail" {
            "failed"
        } else {
            "inconclusive"
        },
        &steps,
        &iterations,
        Some(&evidence),
        None,
        Some(&failure),
        None,
        None,
    )
    .await;
}

/// One repair attempt: deterministic first, then the designated
/// reviser profile. A reviser may also propose a script-handler
/// draft; the draft is created in the local handler repo (draft
/// branch only — no commit/pin/push), and a revised definition
/// referencing that unpinned handler is NOT applied: the blocker
/// is reported for human review/commit/pin instead.
#[allow(clippy::too_many_arguments)]
async fn repair_once(
    st: &AppState,
    owner_id: &str,
    conversation_id: &str,
    autonomous_id: &str,
    proposal: &Value,
    expected: &Value,
    report: &Value,
    dry: Option<&Value>,
    cfg: &LoopConfig,
) -> Value {
    let definition = proposal["definition_json"].clone();
    let designated = cfg
        .reviser_profile_id
        .as_deref()
        .or(cfg.judge.profile_id.as_deref());
    // 1. Deterministic repairs.
    if let Some((revised, changes)) = deterministic_repair(
        &definition,
        &cfg.params,
        expected["prompt_text"].as_str().unwrap_or_default(),
        &cfg.agent_policy,
        designated,
    ) {
        return apply_revision(
            st,
            owner_id,
            proposal,
            revised,
            None,
            "deterministic",
            changes.join("; "),
            json!({"changes": changes}),
        )
        .await;
    }
    // 2. LLM reviser.
    let Some(profile_id) = &cfg.reviser_profile_id else {
        return json!({
            "outcome": "blocked",
            "method": "none",
            "blocker": "no deterministic repair applies and no reviser \
                        profile is designated",
            "next_action": "designate a direct-LLM profile for repair, \
                            or revise the proposal manually in the inspector",
        });
    };
    let Some(profile) = load_profile(st, profile_id).await else {
        return json!({
            "outcome": "blocked", "method": "llm_reviser",
            "blocker": format!("reviser profile {profile_id} not found"),
            "next_action": "designate an existing direct-LLM profile",
        });
    };
    if profile["executor_kind"].as_str() != Some("llm") {
        return json!({
            "outcome": "blocked", "method": "llm_reviser",
            "blocker": format!(
                "reviser profile {profile_id} is executor_kind={} — only \
                 direct-LLM profiles can revise in the autonomous loop",
                profile["executor_kind"].as_str().unwrap_or("acp")),
            "next_action": "designate a direct-LLM profile for repair",
        });
    }
    // RSI R3 outcome feedback: open repair signals for this
    // proposal / its target template feed the reviser, so failed
    // or edited runs shape the repair instead of being rediscovered.
    let signals = crate::r3::open_signals_for(st, owner_id, proposal).await;
    let signals_text = if signals.is_empty() {
        "none recorded".to_string()
    } else {
        signals
            .iter()
            .map(|s| {
                format!(
                    "- [{} x{}] {}",
                    s["kind"].as_str().unwrap_or("signal"),
                    s["occurrences"].as_u64().unwrap_or(1),
                    s["summary"].as_str().unwrap_or("")
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let prompt = format!(
        "You repair a converted workflow template so that dry-running \
         it on the same input reproduces the source chat output.\n\n\
         Current template definition JSON:\n{}\n\n\
         Expected output (source chat):\n{}\n\n\
         Equivalence report from the last dry run:\n{}\n\n\
         Dry-run final output:\n{}\n\n\
         Outcome feedback signals from failed/edited runs of this \
         workflow (repair these causes too, not just the mismatch):\n{}\n\n\
         Reply with ONLY a JSON object:\n\
         {{\"definition\": <full revised template definition>,\n\
          \"transition_provenance\": [{{\"transition_key\": \"...\", \
         \"source_refs\": [], \"effect_class\": \"pure|local_idempotent|\
         external_non_idempotent\"}}],\n\
          \"rationale\": \"<what you changed and why>\",\n\
          \"script_handler_draft\": null}}\n\n\
         Rules: keep transition keys stable where possible; do not \
         hard-code the expected output as a literal unless the \
         workflow is genuinely a constant; effect classes may never \
         be downgraded. If a new script handler is truly required, \
         set script_handler_draft to {{\"namespace\": \"...\", \
         \"name\": \"...\", \"language\": \"python|typescript|bash\", \
         \"source\": \"...\", \"description\": \"...\", \
         \"effect_class\": \"pure|local_idempotent|\
         external_non_idempotent\", \"mutating\": false}} — it will \
         be created as an uncommitted draft for human review and \
         the definition must NOT reference it yet.",
        excerpt(&definition.to_string(), 12000),
        excerpt(
            &expected["final_output"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| {
                    expected["final_text"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string()
                }),
            4000
        ),
        excerpt(&report.to_string(), 6000),
        excerpt(
            &dry.map(|d| d["final_output"].to_string())
                .unwrap_or_else(|| "null".into()),
            4000
        ),
        excerpt(&signals_text, 3000),
    );
    let messages = vec![
        json!({"role": "system", "content":
            "You repair workflow template JSON and reply with strict JSON only."}),
        json!({"role": "user", "content": prompt}),
    ];
    let (text, meta) = match reviser_text(
        st,
        owner_id,
        conversation_id,
        autonomous_id,
        &profile,
        messages,
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            return json!({
                "outcome": "blocked", "method": "llm_reviser",
                "blocker": format!("reviser call failed: {e}"),
                "next_action": "check the reviser profile/provider, or revise manually",
            })
        }
    };
    let Some(reply) = parse_json_object(&text) else {
        return json!({
            "outcome": "blocked", "method": "llm_reviser",
            "blocker": format!("reviser reply was not a JSON object: {}",
                               excerpt(&text, 240)),
            "next_action": "re-run with a stronger reviser model, or revise manually",
            "reviser": meta,
        });
    };
    // Script-handler draft: create draft-only, never reference it.
    let mut draft_info = Value::Null;
    if let Some(draft) = reply.get("script_handler_draft").filter(|d| d.is_object()) {
        match crate::handler_registry::create_draft_value(
            st,
            owner_id,
            crate::handler_registry::LOCAL_REPO_ID,
            draft,
        )
        .await
        {
            Ok((_, created)) => {
                draft_info = created;
            }
            Err(e) => {
                return json!({
                    "outcome": "blocked", "method": "llm_reviser_script_draft",
                    "blocker": format!("script handler draft could not be created: {}", e.1),
                    "next_action": "review the draft spec in the handler registry UI",
                    "reviser": meta,
                });
            }
        }
    }
    let Some(revised) = reply.get("definition").filter(|d| d.is_object()).cloned() else {
        if !draft_info.is_null() {
            return json!({
                "outcome": "blocked", "method": "llm_reviser_script_draft",
                "script_handler_draft": draft_info,
                "blocker": "reviser proposed a script handler draft; it was \
                            created uncommitted in the local handler repo \
                            and cannot be referenced until reviewed, \
                            committed, and pinned",
                "next_action": "review/commit the draft handler, confirm the \
                                registry pin, then re-run autonomous conversion",
                "rationale": reply["rationale"],
                "reviser": meta,
            });
        }
        return json!({
            "outcome": "blocked", "method": "llm_reviser",
            "blocker": "reviser reply carried no revised definition",
            "next_action": "re-run with a stronger reviser model, or revise manually",
            "reviser": meta,
        });
    };
    if !draft_info.is_null() {
        let draft_key = draft_info["handler_key"].as_str().unwrap_or_default();
        let references_draft = revised["transitions"]
            .as_array()
            .map(|ts| {
                ts.iter()
                    .any(|t| t["handler_key"].as_str() == Some(draft_key))
            })
            .unwrap_or(false);
        if references_draft {
            return json!({
                "outcome": "blocked", "method": "llm_reviser_script_draft",
                "script_handler_draft": draft_info,
                "blocker": format!(
                    "revised definition references draft handler {draft_key}, \
                     which is uncommitted/unpinned; not applied"),
                "next_action": "review/commit the draft handler, confirm the \
                                registry pin, then re-run autonomous conversion",
                "rationale": reply["rationale"],
                "reviser": meta,
            });
        }
    }
    let mut applied = apply_revision(
        st,
        owner_id,
        proposal,
        revised,
        reply.get("transition_provenance"),
        "llm_reviser",
        reply["rationale"].as_str().unwrap_or_default().to_string(),
        json!({"reviser": meta, "script_handler_draft": draft_info}),
    )
    .await;
    applied["rationale"] = reply["rationale"].clone();
    applied
}

#[allow(clippy::too_many_arguments)]
async fn apply_revision(
    st: &AppState,
    owner_id: &str,
    proposal: &Value,
    revised: Value,
    reviser_provenance: Option<&Value>,
    method: &str,
    rationale: String,
    extra: Value,
) -> Value {
    let old_definition = proposal["definition_json"].clone();
    let (draft, corrections) = draft_for_revision(proposal, revised.clone(), reviser_provenance);
    let body = json!({"llm_draft": draft});
    match revise_proposal_inner(
        st,
        owner_id,
        proposal["id"].as_str().unwrap_or_default(),
        &body,
    )
    .await
    {
        Ok(view) => {
            if view["status"].as_str() == Some("validated") {
                json!({
                    "outcome": "revised",
                    "method": method,
                    "rationale": rationale,
                    "effect_class_corrections": corrections,
                    "diff": definition_diff(&old_definition, &revised),
                    "new_definition_hash": view["definition_hash"],
                    "extra": extra,
                })
            } else {
                json!({
                    "outcome": "blocked",
                    "method": method,
                    "blocker": format!(
                        "revised definition was rejected: {}",
                        view["validation_errors"]),
                    "next_action": "review the rejected revision in the inspector",
                    "diff": definition_diff(&old_definition, &revised),
                    "extra": extra,
                })
            }
        }
        Err(e) => json!({
            "outcome": "blocked",
            "method": method,
            "blocker": format!("revision could not be applied: {}", e.1),
            "next_action": "revise the proposal manually in the inspector",
            "extra": extra,
        }),
    }
}

// ---------- endpoints ----------

/// POST /api/v1/workflow-proposals/{id}/autonomous-convert
/// {profile_id? | judge_profile_id?, reviser_profile_id?,
///  judge_threshold? (default 0.8), max_iterations? (repair
///  iterations, default 3, cap 5), agent_task_policy?,
///  params?, workspace_id?, worktree_id?,
///  expected_output? | expected_text?, expected_transitions?,
///  publish? (default true), acknowledge_review_flags?}
/// Starts the bounded loop in the background (202 + record);
/// progress steps land in the chat and on the record. A running
/// loop for the same proposal is returned instead of duplicated.
pub async fn autonomous_convert(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let body = if body.is_object() { body } else { json!({}) };
    let parsed = parse_config(&body)?;
    let proposal = owned_proposal(&st, &owner_id, &id).await?;
    if proposal["proposal_kind"] == "enhancement" && parsed.held_out_variants.is_empty() {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "enhancement proposals require at least one held_out_variants              entry (params + expected output): equivalence on the pinned              input alone does not prove the revision generalises",
        ));
    }
    if proposal["status"].as_str() == Some("published") {
        return Err(err(
            StatusCode::CONFLICT,
            "proposal is already published; autonomous conversion \
             verifies a validated proposal before publish",
        ));
    }
    if let Some(running) = fetch_one(
        &st.pool,
        "SELECT * FROM workflow_autonomous_conversions \
         WHERE proposal_id = ? AND owner_id = ? AND status = 'running' \
         ORDER BY created_at DESC LIMIT 1",
        &[json!(id), json!(owner_id)],
    )
    .await?
    {
        return Ok((StatusCode::OK, Json(view(&running))).into_response());
    }
    let expected = capture_expected(&st, &proposal, &body).await;
    let autonomous_id = new_id();
    let now = now_rfc3339();
    let config = json!({
        "profile_id": body["profile_id"],
        "judge_profile_id": body["judge_profile_id"],
        "reviser_profile_id": body["reviser_profile_id"],
        "judge_threshold": body["judge_threshold"].as_f64()
            .unwrap_or(DEFAULT_JUDGE_THRESHOLD),
        "max_iterations": body["max_iterations"].as_u64()
            .or_else(|| body["max_repairs"].as_u64())
            .unwrap_or(DEFAULT_MAX_REPAIRS),
        "agent_task_policy": body["agent_task_policy"].as_str().unwrap_or("mock"),
        "params": body.get("params").cloned().unwrap_or_else(|| json!({})),
        "publish": body["publish"].as_bool().unwrap_or(true),
        "acknowledge_review_flags":
            body["acknowledge_review_flags"].as_bool().unwrap_or(false),
        "held_out_variants": parsed.held_out_variants,
        "proposal_kind": proposal["proposal_kind"],
    });
    crate::db::execute(
        &st.pool,
        "INSERT INTO workflow_autonomous_conversions (id, owner_id, \
         proposal_id, conversation_id, status, config_json, \
         expected_json, iterations_json, steps_json, created_at, \
         updated_at) VALUES (?,?,?,?, 'running', ?,?, '[]', '[]', ?,?)",
        &[
            json!(autonomous_id),
            json!(owner_id),
            json!(id),
            proposal["conversation_id"].clone(),
            json!(config.to_string()),
            json!(expected.to_string()),
            json!(now.clone()),
            json!(now),
        ],
    )
    .await?;
    let record = load_record(&st, &autonomous_id)
        .await
        .ok_or_else(|| not_found("autonomous conversion"))?;
    sync_chat(&st, &record).await;
    let spawn_st = st.clone();
    let spawn_id = autonomous_id.clone();
    tokio::spawn(async move {
        run_loop(spawn_st, owner_id, spawn_id, body).await;
    });
    Ok((StatusCode::ACCEPTED, Json(view(&record))).into_response())
}

pub async fn get_autonomous(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let row = fetch_one(
        &st.pool,
        "SELECT * FROM workflow_autonomous_conversions WHERE id = ? AND owner_id = ?",
        &[json!(id), json!(owner_id)],
    )
    .await?
    .ok_or_else(|| not_found("autonomous conversion"))?;
    Ok(Json(view(&row)).into_response())
}

pub async fn list_autonomous(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let mut sql = "SELECT * FROM workflow_autonomous_conversions WHERE owner_id = ?".to_string();
    let mut binds = vec![json!(owner_id)];
    for (param, column) in [
        ("proposal_id", "proposal_id"),
        ("conversation_id", "conversation_id"),
    ] {
        if let Some(value) = q.get(param) {
            sql.push_str(&format!(" AND {column} = ?"));
            binds.push(json!(value));
        }
    }
    sql.push_str(" ORDER BY created_at DESC LIMIT 100");
    let rows = fetch_all(&st.pool, &sql, &binds).await?;
    Ok(Json(json!({
        "items": rows.iter().map(view).collect::<Vec<_>>()
    }))
    .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_text_whitespace_policy() {
        assert!(exact_compare(&json!("a\r\nb  \n"), &json!({"text": "\na\nb\n"})).0);
        assert!(!exact_compare(&json!("a b"), &json!({"text": "a  b"})).0);
        assert!(!exact_compare(&json!("Answer"), &json!({"text": "answer"})).0);
    }

    #[test]
    fn exact_json_canonical_and_anchor_stripped() {
        let (pass, _) = exact_compare(
            &json!({"b": 1, "a": [1, 2]}),
            &json!({"a": [1, 2], "b": 1, "_dry_run": {"mocked": false}}),
        );
        assert!(pass);
        assert!(!exact_compare(&json!({"a": 1}), &json!({"a": 1, "extra": 2})).0);
    }

    #[test]
    fn excerpt_prefix_passes_with_note() {
        let (pass, detail) = exact_compare(
            &json!("hello world, full answer"),
            &json!({"source_final_answer_excerpt": "hello world"}),
        );
        assert!(pass, "{detail}");
        assert!(detail.contains("excerpt"));
    }

    #[test]
    fn parse_judge_json_variants() {
        assert_eq!(
            parse_json_object("```json\n{\"score\": 0.9}\n```").unwrap()["score"],
            json!(0.9)
        );
        assert_eq!(
            parse_json_object("verdict: {\"score\": 0.2, \"rationale\": \"x\"} done").unwrap()
                ["score"],
            json!(0.2)
        );
        assert!(parse_json_object("no json here").is_none());
    }

    #[test]
    fn deterministic_param_and_profile_repairs() {
        let def = json!({
            "params": [{"name": "prompt", "type": "string", "required": true}],
            "transitions": [{"key": "agent", "handler_key": "raxor.agent_task",
                             "args": {"profile_id": "default"}}],
        });
        let (revised, changes) =
            deterministic_repair(&def, &json!({}), "do it", "readonly", Some("llm-1")).unwrap();
        assert_eq!(revised["params"][0]["default"], json!("do it"));
        assert_eq!(
            revised["transitions"][0]["args"]["profile_id"],
            json!("llm-1")
        );
        assert_eq!(changes.len(), 2);
        assert!(deterministic_repair(&def, &json!({"prompt": "x"}), "", "mock", None).is_none());
    }
}
