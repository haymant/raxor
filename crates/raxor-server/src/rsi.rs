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
