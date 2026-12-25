//! Bounded concurrent subagent dispatch with join policies.
//!
//! Provenance: semantics adapted from RIGA
//! (https://github.com/haymant/riga) at commit
//! `7f0bc6e90f76d050876434d463be0916d47f27a0`, MIT License,
//! Copyright (c) 2026 Haymant — sibling subagent dispatches run
//! concurrently (`crates/riga-server/src/ws.rs`, the
//! `dispatch_indices` fan-out), `dispatch_subagent`'s depth bound
//! (`depth + 1 > MAX_TASK_DEPTH`), profile-restricted tool sets,
//! shared cancellation flag reaching children, and child failure
//! preserved in the parent outcome ("do not re-dispatch it the
//! same way"). RAXOR changes: children execute through the
//! `raxor_execution::TaskExecutor` contract (ACP adapter in
//! production) instead of RIGA's provider loop; ids are
//! caller-supplied RAXOR task ids; concurrency, depth, child
//! count, and total tasks are configurable bounds; join policy is
//! explicit; cancellation propagates via executor `cancel` to
//! every active descendant; each child carries its own
//! profile/tool-allowlist/workspace/timeout record.

use crate::policy::{allowed_tools_for, find_agent_profile, AgentProfile};
use crate::task_tree::{TaskLimits, TaskRecord, TaskState, TaskTree};
use raxor_execution::{CancelReason, ExecutorEventKind, TaskExecutor, TaskHandle, TaskRequest};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::{watch, Semaphore};

/// How child outcomes combine into the parent outcome (§10 R2:
/// "preserve child failures in parent outcomes and support
/// declared join policy").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JoinPolicy {
    /// All children must succeed; first failure cancels the rest.
    AllOrNothing,
    /// Every child settles; successes and failures are all
    /// preserved and the join itself succeeds if at least the
    /// dispatch ran (parent decides from the records).
    CollectAll,
    /// First success wins; remaining children are cancelled.
    /// Fails only if every child fails.
    FirstSuccess,
}

impl JoinPolicy {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "all_or_nothing" | "all" => Some(Self::AllOrNothing),
            "collect_all" | "collect" => Some(Self::CollectAll),
            "first_success" | "any" => Some(Self::FirstSuccess),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AllOrNothing => "all_or_nothing",
            Self::CollectAll => "collect_all",
            Self::FirstSuccess => "first_success",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatchLimits {
    pub task: TaskLimits,
    pub max_concurrent: usize,
}

impl Default for DispatchLimits {
    fn default() -> Self {
        Self {
            task: TaskLimits::default(),
            max_concurrent: 4,
        }
    }
}

/// One child to dispatch. `task_id` is the canonical RAXOR id
/// (already persisted by the caller when durability is needed).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChildSpec {
    pub task_id: String,
    /// Subagent profile name/alias (explore/plan/build/review).
    pub profile: String,
    pub instruction: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_id: Option<String>,
    /// Optional caller allowlist, intersected with the profile's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_allowlist: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Executor-facing request template; the dispatcher fills
    /// task/parent/depth/profile/capabilities from the spec.
    pub request: TaskRequest,
}

/// Normalized child outcome record (R2): own task id, parent,
/// depth, profile, allowlist, status, output/error preserved.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChildOutcome {
    pub task_id: String,
    pub parent_task_id: String,
    pub depth: usize,
    pub profile: String,
    pub read_only: bool,
    pub tool_allowlist: Vec<String>,
    pub status: TaskState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JoinOutcome {
    pub policy: JoinPolicy,
    pub parent_task_id: String,
    pub children: Vec<ChildOutcome>,
    /// Whether the join policy is satisfied.
    pub ok: bool,
    pub succeeded: usize,
    pub failed: usize,
    pub cancelled: usize,
}

impl JoinOutcome {
    pub fn to_json(&self) -> Value {
        json!({
            "join_policy": self.policy.as_str(),
            "parent_task_id": self.parent_task_id,
            "ok": self.ok,
            "succeeded": self.succeeded,
            "failed": self.failed,
            "cancelled": self.cancelled,
            "children": self.children.iter().map(|c| json!({
                "task_id": c.task_id,
                "parent_task_id": c.parent_task_id,
                "depth": c.depth,
                "profile": c.profile,
                "read_only": c.read_only,
                "tool_allowlist": c.tool_allowlist,
                "status": c.status,
                "output": c.output,
                "error": c.error,
            })).collect::<Vec<_>>(),
        })
    }
}

/// Cancellation handle for one dispatch: cancelling propagates to
/// every active child through the executor.
#[derive(Clone)]
pub struct DispatchCancel {
    tx: watch::Sender<bool>,
}

impl DispatchCancel {
    pub fn cancel(&self) {
        let _ = self.tx.send(true);
    }
    pub fn is_cancelled(&self) -> bool {
        *self.tx.borrow()
    }
}

/// Handle to a running dispatch (join outcome + task records).
pub type DispatchHandle = tokio::task::JoinHandle<Result<(JoinOutcome, Vec<TaskRecord>), String>>;

pub struct SubagentDispatcher<E: TaskExecutor> {
    executor: Arc<E>,
    limits: DispatchLimits,
}

impl<E: TaskExecutor + 'static> SubagentDispatcher<E> {
    pub fn new(executor: Arc<E>, limits: DispatchLimits) -> Self {
        Self { executor, limits }
    }

    /// Dispatch `children` under `parent_task_id` (at
    /// `parent_depth`) concurrently, bounded by
    /// `max_concurrent`, enforcing depth/fan-out/total limits
    /// before any child starts. Returns the join outcome and the
    /// task tree records. Use [`Self::dispatch_cancellable`] when
    /// the caller needs a cancel handle.
    pub async fn dispatch(
        &self,
        parent_task_id: &str,
        parent_depth: usize,
        children: Vec<ChildSpec>,
        policy: JoinPolicy,
    ) -> Result<(JoinOutcome, Vec<TaskRecord>), String> {
        let (cancel, _rx) = watch::channel(false);
        self.dispatch_inner(parent_task_id, parent_depth, children, policy, cancel)
            .await
    }

    pub fn dispatch_cancellable(
        self: &Arc<Self>,
        parent_task_id: String,
        parent_depth: usize,
        children: Vec<ChildSpec>,
        policy: JoinPolicy,
    ) -> (DispatchCancel, DispatchHandle) {
        let (tx, _rx) = watch::channel(false);
        let cancel = DispatchCancel { tx: tx.clone() };
        let dispatcher = self.clone();
        let handle = tokio::spawn(async move {
            dispatcher
                .dispatch_inner(&parent_task_id, parent_depth, children, policy, tx)
                .await
        });
        (cancel, handle)
    }

    async fn dispatch_inner(
        &self,
        parent_task_id: &str,
        parent_depth: usize,
        children: Vec<ChildSpec>,
        policy: JoinPolicy,
        cancel_tx: watch::Sender<bool>,
    ) -> Result<(JoinOutcome, Vec<TaskRecord>), String> {
        if children.is_empty() {
            return Err("subagent dispatch requires at least one child".into());
        }
        // Validate everything before any child starts: profiles,
        // depth bound (RIGA dispatch_subagent), fan-out, totals.
        if parent_depth >= self.limits.task.max_depth {
            return Err(format!(
                "subagents may not nest beyond {} levels",
                self.limits.task.max_depth
            ));
        }
        if children.len() > self.limits.task.max_children_per_parent {
            return Err(format!(
                "a task may dispatch at most {} subagents at once; \
                 `{parent_task_id}` was given {}",
                self.limits.task.max_children_per_parent,
                children.len()
            ));
        }
        let mut profiles: Vec<AgentProfile> = Vec::new();
        for child in &children {
            let profile = find_agent_profile(&child.profile)
                .ok_or_else(|| format!("unknown subagent profile `{}`", child.profile))?;
            if child.instruction.trim().is_empty() {
                return Err(format!(
                    "subagent child `{}` requires an instruction",
                    child.task_id
                ));
            }
            profiles.push(profile);
        }
        // Task tree rooted at a synthetic depth anchor so depth()
        // arithmetic matches parent_depth: build parent chain.
        let tree = Arc::new(Mutex::new({
            let mut tree = TaskTree::new(self.limits.task);
            // Anchor chain: root at depth 0 .. parent at
            // parent_depth. Only the parent record is reported.
            let mut anchor = "dispatch-anchor-0".to_string();
            tree.root(&anchor, "orchestrator", "dispatch anchor")?;
            for level in 1..parent_depth {
                let next = format!("dispatch-anchor-{level}");
                tree.spawn(&anchor, &next, "orchestrator", "dispatch anchor")?;
                anchor = next;
            }
            if parent_depth == 0 {
                tree.root(parent_task_id, "orchestrator", "parent")
                    .map_err(|_| "duplicate parent task id".to_string())?;
            } else {
                tree.spawn(&anchor, parent_task_id, "orchestrator", "parent")?;
            }
            for (child, profile) in children.iter().zip(&profiles) {
                let depth = tree.spawn(
                    parent_task_id,
                    &child.task_id,
                    &profile.name,
                    &child.instruction.chars().take(120).collect::<String>(),
                )?;
                if let Some(record) = tree.record_mut(&child.task_id) {
                    record.depth = depth;
                    record.workspace_id = child.workspace_id.clone();
                    record.tool_allowlist =
                        allowed_tools_for(profile, None, child.tool_allowlist.as_deref());
                }
            }
            tree
        }));

        let semaphore = Arc::new(Semaphore::new(self.limits.max_concurrent.max(1)));
        let handles: Arc<Mutex<HashMap<String, TaskHandle>>> = Arc::new(Mutex::new(HashMap::new()));
        let mut join_set = tokio::task::JoinSet::new();
        for (child, profile) in children.into_iter().zip(profiles) {
            let executor = self.executor.clone();
            let semaphore = semaphore.clone();
            let handles = handles.clone();
            let tree = tree.clone();
            let parent = parent_task_id.to_string();
            let mut cancel_rx = cancel_tx.subscribe();
            join_set.spawn(async move {
                let allowlist = allowed_tools_for(&profile, None, child.tool_allowlist.as_deref());
                let outcome = run_child(
                    executor,
                    semaphore,
                    handles,
                    &parent,
                    parent_depth + 1,
                    &child,
                    &profile,
                    &allowlist,
                    &mut cancel_rx,
                )
                .await;
                if let Ok(mut tree) = tree.lock() {
                    let _ = tree.set_state(&child.task_id, TaskState::Running);
                    match outcome.status {
                        TaskState::Cancelled => {
                            let _ = tree.set_state(&child.task_id, TaskState::Cancelled);
                        }
                        TaskState::Completed => {
                            let _ = tree.settle(
                                &child.task_id,
                                true,
                                &outcome
                                    .output
                                    .as_ref()
                                    .map(|o| o.to_string())
                                    .unwrap_or_default(),
                            );
                        }
                        _ => {
                            let _ = tree.settle(
                                &child.task_id,
                                false,
                                outcome.error.as_deref().unwrap_or("child failed"),
                            );
                        }
                    }
                }
                outcome
            });
        }

        let mut outcomes: Vec<ChildOutcome> = Vec::new();
        let mut stop_reason: Option<&str> = None;
        while let Some(joined) = join_set.join_next().await {
            let outcome = match joined {
                Ok(outcome) => outcome,
                Err(e) => ChildOutcome {
                    task_id: "unknown".into(),
                    parent_task_id: parent_task_id.into(),
                    depth: parent_depth + 1,
                    profile: "unknown".into(),
                    read_only: true,
                    tool_allowlist: Vec::new(),
                    status: TaskState::Failed,
                    output: None,
                    error: Some(format!("child task panicked: {e}")),
                },
            };
            let failed = outcome.status == TaskState::Failed;
            let succeeded = outcome.status == TaskState::Completed;
            outcomes.push(outcome);
            // Join-policy short-circuit: cancel remaining active
            // children through the executor, keep collecting
            // their settled outcomes (failures preserved).
            let should_stop = match policy {
                JoinPolicy::AllOrNothing => failed,
                JoinPolicy::FirstSuccess => succeeded,
                JoinPolicy::CollectAll => false,
            };
            if should_stop && stop_reason.is_none() && !join_set.is_empty() {
                stop_reason = Some(match policy {
                    JoinPolicy::AllOrNothing => "join policy all_or_nothing: sibling failed",
                    _ => "join policy first_success: sibling succeeded",
                });
                let _ = cancel_tx.send(true);
                cancel_active(&self.executor, &handles).await;
            }
        }
        // Stable order: by task id of dispatch order is lost in
        // JoinSet; sort by task_id for deterministic records.
        outcomes.sort_by(|a, b| a.task_id.cmp(&b.task_id));
        let succeeded = outcomes
            .iter()
            .filter(|o| o.status == TaskState::Completed)
            .count();
        let failed = outcomes
            .iter()
            .filter(|o| o.status == TaskState::Failed)
            .count();
        let cancelled = outcomes
            .iter()
            .filter(|o| o.status == TaskState::Cancelled)
            .count();
        let ok = match policy {
            JoinPolicy::AllOrNothing => failed == 0 && cancelled == 0 && succeeded > 0,
            JoinPolicy::CollectAll => true,
            JoinPolicy::FirstSuccess => succeeded > 0,
        };
        let records = tree
            .lock()
            .unwrap()
            .all()
            .iter()
            .filter(|r| !r.id.starts_with("dispatch-anchor-"))
            .cloned()
            .collect();
        Ok((
            JoinOutcome {
                policy,
                parent_task_id: parent_task_id.into(),
                children: outcomes,
                ok,
                succeeded,
                failed,
                cancelled,
            },
            records,
        ))
    }
}

async fn cancel_active<E: TaskExecutor>(
    executor: &Arc<E>,
    handles: &Arc<Mutex<HashMap<String, TaskHandle>>>,
) {
    let active: Vec<TaskHandle> = handles.lock().unwrap().values().cloned().collect();
    for handle in active {
        let _ = executor.cancel(handle, CancelReason::ParentCancelled).await;
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_child<E: TaskExecutor + 'static>(
    executor: Arc<E>,
    semaphore: Arc<Semaphore>,
    handles: Arc<Mutex<HashMap<String, TaskHandle>>>,
    parent_task_id: &str,
    depth: usize,
    child: &ChildSpec,
    profile: &AgentProfile,
    allowlist: &[String],
    cancel_rx: &mut watch::Receiver<bool>,
) -> ChildOutcome {
    let base = ChildOutcome {
        task_id: child.task_id.clone(),
        parent_task_id: parent_task_id.into(),
        depth,
        profile: profile.name.clone(),
        read_only: profile.read_only,
        tool_allowlist: allowlist.to_vec(),
        status: TaskState::Failed,
        output: None,
        error: None,
    };
    // Bounded concurrency: excess siblings queue on the semaphore;
    // cancellation while queued settles as Cancelled, never runs.
    let permit = tokio::select! {
        permit = semaphore.acquire_owned() => match permit {
            Ok(permit) => permit,
            Err(_) => return ChildOutcome {
                error: Some("dispatch semaphore closed".into()), ..base },
        },
        _ = cancel_rx.changed() => {
            return ChildOutcome { status: TaskState::Cancelled,
                error: Some("cancelled while queued".into()), ..base };
        }
    };
    if *cancel_rx.borrow() {
        return ChildOutcome {
            status: TaskState::Cancelled,
            error: Some("cancelled before dispatch".into()),
            ..base
        };
    }
    let mut request = child.request.clone();
    request.task_id = child.task_id.clone();
    request.parent_task_id = Some(parent_task_id.into());
    request.depth = depth as u32;
    request.instruction = child.instruction.clone();
    if request.workspace_id.is_none() {
        request.workspace_id = child.workspace_id.clone();
    }
    if request.worktree_id.is_none() {
        request.worktree_id = child.worktree_id.clone();
    }
    if let Some(timeout) = child.timeout_ms {
        request.deadline_ms = Some(timeout);
    }
    // Capabilities are the allowlist mapped to RAXOR policy
    // capabilities; the executor/server remains authoritative.
    request.capabilities = allowlist
        .iter()
        .map(|tool| {
            format!(
                "{}:{}",
                crate::policy::ToolRisk::for_tool(tool).capability(),
                tool
            )
        })
        .collect();
    request.context_package = json!({
        "subagent_profile": profile.name,
        "read_only": profile.read_only,
        "tool_allowlist": allowlist,
        "workspace_id": request.workspace_id,
        "parent_task_id": parent_task_id,
        "depth": depth,
    });
    let handle = match executor.start(request).await {
        Ok(handle) => handle,
        Err(e) => {
            return ChildOutcome {
                error: Some(format!("child start failed: {}", e.message)),
                ..base
            }
        }
    };
    handles
        .lock()
        .unwrap()
        .insert(child.task_id.clone(), handle.clone());
    // Cancellation propagation: watch the dispatch cancel flag and
    // forward to the executor for this child.
    let cancel_executor = executor.clone();
    let cancel_handle = handle.clone();
    let mut child_cancel_rx = cancel_rx.clone();
    let cancel_forward = tokio::spawn(async move {
        if *child_cancel_rx.borrow() {
            let _ = cancel_executor
                .cancel(cancel_handle, CancelReason::ParentCancelled)
                .await;
            return;
        }
        if child_cancel_rx.changed().await.is_ok() && *child_cancel_rx.borrow() {
            let _ = cancel_executor
                .cancel(cancel_handle, CancelReason::ParentCancelled)
                .await;
        }
    });
    let terminal = collect_child_terminal(&executor, &handle).await;
    cancel_forward.abort();
    handles.lock().unwrap().remove(&child.task_id);
    drop(permit);
    match terminal {
        Ok(event) => match event.kind {
            ExecutorEventKind::Completed => ChildOutcome {
                status: TaskState::Completed,
                output: Some(event.payload["output"].clone()),
                ..base
            },
            ExecutorEventKind::Cancelled => ChildOutcome {
                status: TaskState::Cancelled,
                error: Some(
                    event.payload["message"]
                        .as_str()
                        .unwrap_or("child cancelled")
                        .into(),
                ),
                ..base
            },
            _ => ChildOutcome {
                status: TaskState::Failed,
                error: Some(format!(
                    "{} subagent failed: {}. Do not re-dispatch it the same way — \
                     change its prompt or profile, or do the work directly.",
                    profile.name,
                    event.payload["message"].as_str().unwrap_or("child failed")
                )),
                ..base
            },
        },
        Err(message) => ChildOutcome {
            error: Some(message),
            ..base
        },
    }
}

/// Attach/collect through gate parks (same cursor discipline as
/// the server adapter's collect_terminal, executor-generic).
async fn collect_child_terminal<E: TaskExecutor>(
    executor: &Arc<E>,
    handle: &TaskHandle,
) -> Result<raxor_execution::ExecutorEvent, String> {
    let mut after = None;
    loop {
        let mut stream = executor
            .attach(handle.clone(), after)
            .await
            .map_err(|e| e.message)?;
        while let Some(event) = stream.next().await {
            after = Some(event.cursor);
            if event.kind.is_terminal() {
                return Ok(event);
            }
        }
        loop {
            let status = executor
                .inspect(handle.clone())
                .await
                .map_err(|e| e.message)?;
            if status.state.is_terminal() || status.state != raxor_execution::TaskState::WaitingGate
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }
}
