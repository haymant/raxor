//! RAXOR subagent dispatch + tool policy (WORKFLOW-ADR §10 Wave
//! R2, acceptance §15.14-15).
//!
//! This is a new RAXOR crate. Per LI's direction there is **no
//! dependency on any RIGA crate**; required RIGA code was copied
//! in and adapted, with attribution/provenance headers on every
//! adapted module (RIGA is MIT, Copyright (c) 2026 Haymant, same
//! owner; reviewed baseline `7f0bc6e`, see
//! `docs/RIGA-INVENTORY.md`):
//!
//! - [`task_tree`] — adapted from `riga-kernel/src/task.rs`
//!   (parent/child/depth/settle, depth+fan-out limits).
//! - [`policy`] — adapted from `riga-kernel/src/policy.rs`
//!   (tool risk/policy), `riga-server/src/catalog.rs` (agent
//!   profiles), and `riga-server/src/ws.rs` (allowlists), with
//!   the unknown-tool default inverted to fail closed.
//! - [`dispatch`] — bounded concurrent sibling dispatch, depth
//!   bound, shared cancellation, and child-failure preservation
//!   adapted from `riga-server/src/ws.rs` (`dispatch_subagent` +
//!   sibling fan-out), re-expressed over the
//!   `raxor_execution::TaskExecutor` contract with explicit join
//!   policies.
//!
//! RAXOR remains authoritative: conversations, workflow runs,
//! task/tool-call records, approvals, and capability grants are
//! server-owned; profiles/allowlists here are policy *inputs*.

pub mod dispatch;
pub mod policy;
pub mod task_tree;

pub use dispatch::{
    ChildOutcome, ChildSpec, DispatchCancel, DispatchLimits, JoinOutcome, JoinPolicy,
    SubagentDispatcher,
};
pub use policy::{
    agent_profiles, allowed_tools_for, authorize_tool, find_agent_profile, requires_approval,
    tool_name_for_acp, AgentProfile, ApprovalDecision, ToolPolicy, ToolRisk,
};
pub use task_tree::{TaskLimits, TaskRecord, TaskState, TaskTree};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Normalized tool-call record (R2): one row per tool execution,
/// cross-linked to task / transition / approval so the UI can
/// navigate task ↔ tool part ↔ Petri transition without
/// duplicating execution records (§15.15). Mirrors the server
/// `tool_calls` table shape.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NormalizedToolCall {
    pub id: String,
    pub task_id: Option<String>,
    pub workflow_run_id: Option<String>,
    pub transition_execution_id: Option<String>,
    pub tool_name: String,
    pub status: String,
    pub capability: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_call_id: Option<String>,
}

/// UI navigation anchor (§15.15): stable DOM id + cross-links for
/// one task / tool call / transition execution / gate / artifact.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Anchor {
    /// task | tool_call | transition | gate | artifact
    pub kind: String,
    pub id: String,
    pub anchor_id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transition_execution_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transition_key: Option<String>,
}

/// Stable, DOM-safe anchor id for a record kind + id. Must match
/// the UI helper `workflowAnchorId` in
/// `packages/raxor-ui/src/workflows.tsx`.
pub fn anchor_id(kind: &str, id: &str) -> String {
    let sanitized: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    format!("workflow-{kind}-{sanitized}")
}

fn str_field(row: &Value, key: &str) -> Option<String> {
    row[key].as_str().map(|s| s.to_string())
}

/// Build anchors from a workflow-run snapshot's normalized
/// records (tasks, tool_calls, transition_executions, pending
/// gates, artifacts). Pure projection of existing records — no
/// new execution state.
pub fn anchors_from_snapshot(snapshot: &Value) -> Vec<Anchor> {
    let mut anchors = Vec::new();
    let executions: Vec<&Value> = snapshot["transition_executions"]
        .as_array()
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    let transition_key_for = |execution_id: &Option<String>| -> Option<String> {
        execution_id.as_ref().and_then(|eid| {
            executions
                .iter()
                .find(|e| e["id"].as_str() == Some(eid.as_str()))
                .and_then(|e| str_field(e, "transition_key"))
        })
    };
    if let Some(tasks) = snapshot["tasks"].as_array() {
        for task in tasks {
            let Some(id) = str_field(task, "id") else {
                continue;
            };
            let execution_id = str_field(task, "transition_execution_id");
            anchors.push(Anchor {
                anchor_id: anchor_id("task", &id),
                label: format!(
                    "{} task {} ({})",
                    task["kind"].as_str().unwrap_or("task"),
                    &id[..id.len().min(8)],
                    task["status"].as_str().unwrap_or("?")
                ),
                kind: "task".into(),
                transition_key: transition_key_for(&execution_id),
                transition_execution_id: execution_id,
                task_id: Some(id.clone()),
                id,
            });
        }
    }
    if let Some(tool_calls) = snapshot["tool_calls"].as_array() {
        for call in tool_calls {
            let Some(id) = str_field(call, "id") else {
                continue;
            };
            let execution_id = str_field(call, "transition_execution_id");
            anchors.push(Anchor {
                anchor_id: anchor_id("tool-call", &id),
                label: format!(
                    "tool {} ({})",
                    call["tool_name"].as_str().unwrap_or("tool"),
                    call["status"].as_str().unwrap_or("?")
                ),
                kind: "tool_call".into(),
                transition_key: transition_key_for(&execution_id),
                transition_execution_id: execution_id,
                task_id: str_field(call, "task_id"),
                id,
            });
        }
    }
    for exec in &executions {
        let Some(id) = str_field(exec, "id") else {
            continue;
        };
        anchors.push(Anchor {
            anchor_id: anchor_id("transition", &id),
            label: format!(
                "transition {} attempt {} ({})",
                exec["transition_key"].as_str().unwrap_or("?"),
                exec["attempt"].as_i64().unwrap_or(0),
                exec["status"].as_str().unwrap_or("?")
            ),
            kind: "transition".into(),
            transition_key: str_field(exec, "transition_key"),
            transition_execution_id: Some(id.clone()),
            task_id: None,
            id,
        });
    }
    if let Some(gates) = snapshot["pending_gates"].as_array() {
        for gate in gates {
            let Some(id) = str_field(gate, "id") else {
                continue;
            };
            let execution_id = str_field(gate, "transition_execution_id");
            anchors.push(Anchor {
                anchor_id: anchor_id("gate", &id),
                label: format!("{} gate", gate["kind"].as_str().unwrap_or("gate")),
                kind: "gate".into(),
                transition_key: transition_key_for(&execution_id),
                transition_execution_id: execution_id,
                task_id: str_field(gate, "task_id"),
                id,
            });
        }
    }
    if let Some(artifacts) = snapshot["artifacts"].as_array() {
        for artifact in artifacts {
            let Some(id) = str_field(artifact, "id") else {
                continue;
            };
            let execution_id = str_field(artifact, "transition_execution_id");
            anchors.push(Anchor {
                anchor_id: anchor_id("artifact", &id),
                label: format!(
                    "artifact {}",
                    artifact["name"].as_str().unwrap_or(&id[..id.len().min(8)])
                ),
                kind: "artifact".into(),
                transition_key: transition_key_for(&execution_id),
                transition_execution_id: execution_id,
                task_id: str_field(artifact, "task_id"),
                id,
            });
        }
    }
    anchors
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn anchors_cross_link_task_tool_transition() {
        let snapshot = json!({
            "tasks": [{"id": "task-1", "kind": "agent_task", "status": "running",
                       "transition_execution_id": "exec-1"}],
            "tool_calls": [{"id": "wftool-1", "task_id": "task-1",
                            "transition_execution_id": "exec-1",
                            "tool_name": "write", "status": "completed"}],
            "transition_executions": [{"id": "exec-1", "transition_key": "build",
                                        "attempt": 1, "status": "claimed"}],
            "pending_gates": [{"kind": "approval", "id": "gate-1",
                               "task_id": "task-1",
                               "transition_execution_id": "exec-1"}],
            "artifacts": [{"id": "art-1", "name": "out.txt", "task_id": "task-1",
                           "transition_execution_id": "exec-1"}],
        });
        let anchors = anchors_from_snapshot(&snapshot);
        assert_eq!(anchors.len(), 5);
        let tool = anchors.iter().find(|a| a.kind == "tool_call").unwrap();
        assert_eq!(tool.anchor_id, "workflow-tool-call-wftool-1");
        assert_eq!(tool.task_id.as_deref(), Some("task-1"));
        assert_eq!(tool.transition_key.as_deref(), Some("build"));
        assert_eq!(anchor_id("task", "a/b c"), "workflow-task-a-b-c");
    }
}
