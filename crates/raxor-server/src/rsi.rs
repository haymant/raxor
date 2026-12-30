//! RSI coordinator wiring (docs/RSI-COORDINATOR.md).
//! Projects persisted conversation parts into pure-core
//! `RsiEvent`s and returns the deterministic verdict. All
//! stall/cluster logic lives in `raxor_workflow::rsi`.

use crate::db::fetch_all;
use crate::AppState;
use raxor_workflow::rsi::{analyze, Analysis, RsiEvent};
use serde_json::{json, Value};

pub fn project_parts(parts: &[Value]) -> Vec<RsiEvent> {
    let mut events = Vec::new();
    for part in parts {
        match part["type"].as_str() {
            Some("tool-call") => {
                let name = part["toolName"].as_str().unwrap_or("tool").to_string();
                if part["isError"] == true {
                    let error = part["result"]
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| part["result"].to_string());
                    events.push(RsiEvent::ToolError { name, error });
                } else {
                    // File-mutating tools count as progress.
                    if matches!(
                        name.as_str(),
                        "write" | "edit" | "patch" | "publish_artifact"
                    ) {
                        events.push(RsiEvent::FileChange { path: name.clone() });
                    }
                    events.push(RsiEvent::ToolCall { name });
                }
            }
            Some("text") => {}
            _ => {}
        }
    }
    events
}

pub async fn analyze_conversation(st: &AppState, conversation_id: &str) -> Analysis {
    let rows = fetch_all(
        &st.pool,
        "SELECT role, content_json, parts_json FROM messages \
         WHERE conversation_id=? ORDER BY sequence DESC LIMIT 30",
        &[json!(conversation_id)],
    )
    .await
    .unwrap_or_default();
    let mut events = Vec::new();
    for row in rows.iter().rev() {
        if row["role"].as_str() == Some("user") {
            let text = row["content_json"]["text"]
                .as_str()
                .unwrap_or("")
                .to_ascii_lowercase();
            if ["wrong", "try again", "still broken", "not fixed"]
                .iter()
                .any(|c| text.contains(c))
            {
                events.push(RsiEvent::UserCorrection);
            }
        }
        if let Some(parts) = row["parts_json"].as_array() {
            events.extend(project_parts(parts));
        }
    }
    analyze(&events)
}

/// Distill a stalled episode into a draft Lesson token
/// (Claim color, tier0_lexicon, machine review) in the lake.
/// Promotion requires verification/review — never automatic.
pub async fn distill_lesson(st: &AppState, conversation_id: &str, analysis: &Analysis) {
    if !analysis.is_stalled() {
        return;
    }
    let now = raxor_core::now_rfc3339();
    let payload = json!({
        "claim_id": format!("rsi-lesson-{conversation_id}"),
        "entity_id": conversation_id,
        "direction": "neutral",
        "quote": analysis.ledger,
        "known_at": now,
        "tier": "tier0_lexicon",
        "extractor": "rsi-coordinator",
        "extractor_version": "v1",
        "kind": "lesson_draft",
        "review": "machine",
    });
    let _ = crate::token_lake::put_token(
        st,
        "local",
        crate::token_lake::PutRequest {
            color: "Claim".into(),
            payload,
            known_at: Some(now),
            producer: raxor_workflow::token_lake::Producer {
                kind: "workflow_transition".into(),
                transition: Some("rsi.distill_lesson".into()),
                run_id: None,
                tier_raise_by: None,
            },
            links: vec![],
            supersedes: None,
        },
    )
    .await;
}

/// Knowledge definitions: git-versioned text (shareable),
/// embedded seed + optional RAXOR_RSI_KNOWLEDGE_DIR checkout.
/// Utility state is DB-only (per-deployment measurement).
pub fn knowledge_entries() -> Vec<raxor_workflow::rsi::KnowledgeEntry> {
    let mut entries = Vec::new();
    if let Some(e) = raxor_workflow::rsi::parse_knowledge(
        include_str!("../../../examples/rsi-knowledge/api-prop-mismatch/knowledge.toml"),
        include_str!("../../../examples/rsi-knowledge/api-prop-mismatch/KNOWLEDGE.md"),
    ) {
        entries.push(e);
    }
    if let Ok(dir) = std::env::var("RAXOR_RSI_KNOWLEDGE_DIR") {
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for entry in rd.flatten() {
                let p = entry.path();
                if let (Ok(toml), Ok(md)) = (
                    std::fs::read_to_string(p.join("knowledge.toml")),
                    std::fs::read_to_string(p.join("KNOWLEDGE.md")),
                ) {
                    if let Some(e) = raxor_workflow::rsi::parse_knowledge(&toml, &md) {
                        if !entries.iter().any(|x| x.id == e.id) {
                            entries.push(e);
                        }
                    }
                }
            }
        }
    }
    entries
}

/// Record a firing/holdout and return whether to inject.
/// Archived entries never inject. Holdout ~1/5 for utility
/// measurement (deterministic per episode).
pub async fn knowledge_gate(
    st: &AppState,
    entry_id: &str,
    episode_id: &str,
    model_scope: &str,
) -> bool {
    let now = raxor_core::now_rfc3339();
    let row = crate::db::fetch_one(
        &st.pool,
        "SELECT archived, model_scope, helped, not_helped \
         FROM rsi_knowledge_utility WHERE entry_id=?",
        &[json!(entry_id)],
    )
    .await
    .ok()
    .flatten();
    if let Some(r) = &row {
        if r["archived"].as_i64().unwrap_or(0) != 0 {
            return false;
        }
        // Model-scope change decays evidence toward neutral.
        if r["model_scope"].as_str().unwrap_or("") != model_scope && !model_scope.is_empty() {
            let _ = crate::db::execute(
                &st.pool,
                "UPDATE rsi_knowledge_utility SET model_scope=?, \
                 helped=helped/2, not_helped=not_helped/2, \
                 updated_at=? WHERE entry_id=?",
                &[json!(model_scope), json!(now), json!(entry_id)],
            )
            .await;
        }
    }
    let held = raxor_workflow::rsi::holdout(entry_id, episode_id);
    let _ = crate::db::execute(
        &st.pool,
        "INSERT INTO rsi_knowledge_utility \
         (entry_id, model_scope, fired, held_out, updated_at) \
         VALUES (?,?,?,?,?) ON CONFLICT(entry_id) DO UPDATE SET \
         fired=fired+?, held_out=held_out+?, last_fired_at=?, \
         updated_at=?",
        &[
            json!(entry_id),
            json!(model_scope),
            json!(if held { 0 } else { 1 }),
            json!(if held { 1 } else { 0 }),
            json!(now),
            json!(if held { 0 } else { 1 }),
            json!(if held { 1 } else { 0 }),
            json!(now),
            json!(now),
        ],
    )
    .await;
    !held
}

/// Record outcome and archive if proven unhelpful.
pub async fn knowledge_outcome(st: &AppState, entry_id: &str, helped: bool) {
    let now = raxor_core::now_rfc3339();
    let _ = crate::db::execute(
        &st.pool,
        "UPDATE rsi_knowledge_utility SET \
         helped=helped+?, not_helped=not_helped+?, updated_at=? \
         WHERE entry_id=?",
        &[
            json!(if helped { 1 } else { 0 }),
            json!(if helped { 0 } else { 1 }),
            json!(now),
            json!(entry_id),
        ],
    )
    .await;
    if let Ok(Some(r)) = crate::db::fetch_one(
        &st.pool,
        "SELECT helped, not_helped FROM rsi_knowledge_utility \
         WHERE entry_id=?",
        &[json!(entry_id)],
    )
    .await
    {
        let u = raxor_workflow::rsi::Utility {
            helped: r["helped"].as_i64().unwrap_or(0) as u32,
            not_helped: r["not_helped"].as_i64().unwrap_or(0) as u32,
            ..Default::default()
        };
        if u.should_archive(0) {
            let _ = crate::db::execute(
                &st.pool,
                "UPDATE rsi_knowledge_utility SET archived=1, \
                 updated_at=? WHERE entry_id=?",
                &[json!(now), json!(entry_id)],
            )
            .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projection_detects_clustered_tool_errors() {
        let parts: Vec<Value> = (0..4)
            .map(|i| {
                json!({
                    "type": "tool-call", "toolName": "bash",
                    "isError": true,
                    "result": format!("Resizable invalid element /x/{i}.js:{i}"),
                })
            })
            .collect();
        let events = project_parts(&parts);
        let analysis = analyze(&events);
        assert!(analysis.is_stalled(), "{}", analysis.ledger);
    }

    #[test]
    fn projection_counts_file_change_as_progress() {
        let parts = vec![
            json!({"type":"tool-call","toolName":"edit",
                   "isError":false,"result":"ok"}),
            json!({"type":"tool-call","toolName":"bash",
                   "isError":false,"result":"ok"}),
        ];
        let analysis = analyze(&project_parts(&parts));
        assert_eq!(analysis.file_changes, 1);
        assert!(!analysis.is_stalled());
    }
}
