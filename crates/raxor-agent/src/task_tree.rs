//! Task tree: parent/child/depth/settle semantics.
//!
//! Provenance: adapted from RIGA (https://github.com/haymant/riga)
//! `crates/riga-kernel/src/task.rs` at commit
//! `7f0bc6e90f76d050876434d463be0916d47f27a0`, MIT License,
//! Copyright (c) 2026 Haymant. RAXOR changes: task ids are
//! caller-supplied RAXOR ids (RIGA minted `task-N` ids; RIGA ids
//! must never become RAXOR keys, WORKFLOW-ADR §10 R0), limits are
//! configurable ([`TaskLimits`], defaults keep RIGA's
//! `MAX_TASK_DEPTH = 2` / `MAX_TASK_FANOUT = 4`), records carry
//! profile/workspace/tool-allowlist/join fields for R2, and
//! descendant enumeration supports cancellation propagation.
//! Graph/Plan/TodoList from the RIGA module were not copied
//! (workflow graph semantics live in `raxor-workflow`).

use serde::{Deserialize, Serialize};

/// Lifecycle of a single task. `WaitingForApproval` is a
/// first-class state so the UI can show work blocked on the user
/// without treating it as running. (RIGA `task.rs`, unchanged
/// vocabulary; `WaitingGate` alias semantics match
/// `raxor_execution::TaskState::WaitingGate`.)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Pending,
    Running,
    WaitingForApproval,
    Completed,
    Failed,
    Cancelled,
}

impl TaskState {
    /// A task in a terminal state will not change again.
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

/// Limits that keep a runaway tree from exhausting the process or
/// budget. Defaults are RIGA's `MAX_TASK_DEPTH`/`MAX_TASK_FANOUT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskLimits {
    pub max_depth: usize,
    pub max_children_per_parent: usize,
    pub max_total_tasks: usize,
}

impl Default for TaskLimits {
    fn default() -> Self {
        Self {
            max_depth: MAX_TASK_DEPTH,
            max_children_per_parent: MAX_TASK_FANOUT,
            max_total_tasks: 64,
        }
    }
}

/// RIGA kernel limits (see provenance header).
pub const MAX_TASK_DEPTH: usize = 2;
pub const MAX_TASK_FANOUT: usize = 4;

/// One normalized task record (R2). `id`/`parent_id` are RAXOR
/// task ids; `profile` names the subagent profile (`explore`,
/// `plan`, `build`, `review`, or the root orchestrator).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskRecord {
    pub id: String,
    pub parent_id: Option<String>,
    pub profile: String,
    pub description: String,
    pub state: TaskState,
    pub depth: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_allowlist: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The task tree for one dispatch root.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TaskTree {
    tasks: Vec<TaskRecord>,
    limits: TaskLimits,
}

impl TaskTree {
    pub fn new(limits: TaskLimits) -> Self {
        Self {
            tasks: Vec::new(),
            limits,
        }
    }

    pub fn limits(&self) -> TaskLimits {
        self.limits
    }

    /// Start the root (orchestrator) task under a caller-supplied
    /// RAXOR id.
    pub fn root(&mut self, id: &str, profile: &str, description: &str) -> Result<(), String> {
        self.insert(TaskRecord {
            id: id.to_owned(),
            parent_id: None,
            profile: profile.to_owned(),
            description: description.to_owned(),
            state: TaskState::Running,
            depth: 0,
            workspace_id: None,
            tool_allowlist: Vec::new(),
            result: None,
            error: None,
        })
    }

    /// Dispatch a child task, enforcing the depth, fan-out, and
    /// total limits (RIGA `spawn`, with configurable limits and a
    /// caller-supplied id).
    pub fn spawn(
        &mut self,
        parent_id: &str,
        id: &str,
        profile: &str,
        description: &str,
    ) -> Result<usize, String> {
        let depth = self
            .depth(parent_id)
            .ok_or_else(|| format!("unknown parent task `{parent_id}`"))?;
        if depth >= self.limits.max_depth {
            return Err(format!(
                "task nesting is limited to {} levels; refusing to spawn `{profile}`",
                self.limits.max_depth
            ));
        }
        let children = self.children(parent_id).len();
        if children >= self.limits.max_children_per_parent {
            return Err(format!(
                "a task may dispatch at most {} subagents at once; \
                 `{parent_id}` already has {children}",
                self.limits.max_children_per_parent
            ));
        }
        if self.tasks.len() >= self.limits.max_total_tasks {
            return Err(format!(
                "task tree is limited to {} tasks",
                self.limits.max_total_tasks
            ));
        }
        self.insert(TaskRecord {
            id: id.to_owned(),
            parent_id: Some(parent_id.to_owned()),
            profile: profile.to_owned(),
            description: description.to_owned(),
            state: TaskState::Pending,
            depth: depth + 1,
            workspace_id: None,
            tool_allowlist: Vec::new(),
            result: None,
            error: None,
        })?;
        Ok(depth + 1)
    }

    fn insert(&mut self, record: TaskRecord) -> Result<(), String> {
        if record.id.trim().is_empty() {
            return Err("task id must not be empty".into());
        }
        if self.record(&record.id).is_some() {
            return Err(format!("duplicate task id `{}`", record.id));
        }
        self.tasks.push(record);
        Ok(())
    }

    /// Move a task to a new state. A terminal task is immutable:
    /// a late completion cannot overwrite a cancellation, which
    /// is what makes replay safe. (RIGA `set_state`.)
    pub fn set_state(&mut self, id: &str, state: TaskState) -> Result<(), String> {
        let task = self
            .tasks
            .iter_mut()
            .find(|task| task.id == id)
            .ok_or_else(|| format!("unknown task `{id}`"))?;
        if task.state.is_terminal() {
            return Err(format!("task `{id}` already settled as {:?}", task.state));
        }
        task.state = state;
        Ok(())
    }

    /// Settle a task with its result. Cancellation wins over
    /// completion: a task that was cancelled before its result
    /// arrived stays cancelled. (RIGA `settle`.)
    pub fn settle(&mut self, id: &str, ok: bool, result: &str) -> Result<(), String> {
        let task = self
            .tasks
            .iter_mut()
            .find(|task| task.id == id)
            .ok_or_else(|| format!("unknown task `{id}`"))?;
        if task.state == TaskState::Cancelled {
            return Ok(());
        }
        task.state = if ok {
            TaskState::Completed
        } else {
            TaskState::Failed
        };
        if ok {
            task.result = Some(result.to_owned());
        } else {
            task.error = Some(result.to_owned());
        }
        Ok(())
    }

    pub fn record(&self, id: &str) -> Option<&TaskRecord> {
        self.tasks.iter().find(|task| task.id == id)
    }

    pub fn record_mut(&mut self, id: &str) -> Option<&mut TaskRecord> {
        self.tasks.iter_mut().find(|task| task.id == id)
    }

    pub fn children(&self, id: &str) -> Vec<&TaskRecord> {
        self.tasks
            .iter()
            .filter(|task| task.parent_id.as_deref() == Some(id))
            .collect()
    }

    /// All descendants of `id` (breadth-first), for cancellation
    /// propagation to every active descendant (§10 R2).
    pub fn descendants(&self, id: &str) -> Vec<&TaskRecord> {
        let mut out = Vec::new();
        let mut frontier = vec![id.to_string()];
        while let Some(parent) = frontier.pop() {
            for child in self.children(&parent) {
                frontier.push(child.id.clone());
                out.push(child);
            }
        }
        out
    }

    pub fn all(&self) -> &[TaskRecord] {
        &self.tasks
    }

    /// Depth of `id`, where the root is depth 0. `None` when
    /// unknown. (RIGA `depth`.)
    pub fn depth(&self, id: &str) -> Option<usize> {
        let mut cursor = self.record(id)?;
        let mut depth = 0;
        while let Some(parent) = cursor.parent_id.as_deref() {
            depth += 1;
            cursor = self.record(parent)?;
        }
        Some(depth)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spawn_builds_tree_with_depth_and_parent_links() {
        let mut tree = TaskTree::new(TaskLimits::default());
        tree.root("root", "orchestrator", "root").unwrap();
        assert_eq!(tree.spawn("root", "c1", "explore", "look").unwrap(), 1);
        assert_eq!(tree.spawn("c1", "g1", "plan", "plan").unwrap(), 2);
        assert_eq!(tree.depth("root"), Some(0));
        assert_eq!(tree.depth("g1"), Some(2));
        assert_eq!(tree.children("root").len(), 1);
        assert_eq!(tree.descendants("root").len(), 2);
        // Depth bound: grandchild at MAX_TASK_DEPTH cannot spawn.
        assert!(tree.spawn("g1", "gg", "build", "x").is_err());
    }

    #[test]
    fn fanout_and_total_limits_enforced() {
        let mut tree = TaskTree::new(TaskLimits {
            max_depth: 3,
            max_children_per_parent: 2,
            max_total_tasks: 3,
        });
        tree.root("r", "orchestrator", "").unwrap();
        tree.spawn("r", "a", "explore", "").unwrap();
        tree.spawn("r", "b", "explore", "").unwrap();
        let err = tree.spawn("r", "c", "explore", "").unwrap_err();
        assert!(err.contains("at most 2"), "{err}");
    }

    #[test]
    fn cancellation_wins_over_late_completion() {
        let mut tree = TaskTree::new(TaskLimits::default());
        tree.root("r", "orchestrator", "").unwrap();
        tree.spawn("r", "a", "build", "").unwrap();
        tree.set_state("a", TaskState::Cancelled).unwrap();
        tree.settle("a", true, "late result").unwrap();
        assert_eq!(tree.record("a").unwrap().state, TaskState::Cancelled);
        assert!(tree.set_state("a", TaskState::Running).is_err());
    }

    #[test]
    fn duplicate_and_unknown_ids_rejected() {
        let mut tree = TaskTree::new(TaskLimits::default());
        tree.root("r", "orchestrator", "").unwrap();
        assert!(tree.root("r", "x", "").is_err());
        assert!(tree.spawn("ghost", "a", "explore", "").is_err());
        assert_eq!(tree.depth("ghost"), None);
    }
}
