//! Wave R1 (WORKFLOW-ADR §10.2): headless ACP executor adapter.
//!
//! Implements the R0-frozen `raxor_execution::TaskExecutor` contract
//! over the existing ACP path. The adapter owns task lifecycle
//! bookkeeping only — start (idempotent by task + idempotency key),
//! cursor-based attach/replay, inspect, cancellation propagation,
//! deadline enforcement, and gate parking/resumption. The actual
//! ACP prompt work is a *driver* closure supplied by the caller
//! (`workflows::execute_agent_task` in production, a fake ACP
//! driver in tests); the driver receives a [`DriverContext`] to
//! emit normalized executor events, observe cancellation, register
//! gates, and report the provider session it bound.
//!
//! Gate authority (§9.3): a driver may *request* a gate; it cannot
//! approve its own request. [`TaskExecutor::resume_gate`] rejects
//! empty/self decisions, and the production caller persists the
//! decision in the approvals/elicitations tables (server
//! authoritative) *before* calling `resume_gate` — the adapter
//! wake-up is a latency optimization over the durable poll, never
//! the record of truth.
//!
//! Session labelling (§10 R1): attach/resume is only claimed when
//! the ACP agent advertised `session/resume`/`session/load` and the
//! setup actually reattached. Otherwise the result is labelled
//! `new_session`, or `history_seeded_new_session` when a bounded
//! history/context package was transmitted into the fresh session —
//! never silently presented as a resumed provider session.
//!
//! Restart: entries are in-process. After a restart `inspect` /
//! `attach` on a pre-restart handle return `UnknownTask`; the
//! workflow layer reconciles durable claims (§12) instead of the
//! adapter silently restarting a side effect.

use raxor_execution::{
    BoxFuture, CancelReason, ExecutorCursor, ExecutorError, ExecutorErrorCode, ExecutorEvent,
    ExecutorEventKind, ExecutorResult, GateDecision, GateOutcome, TaskExecutor, TaskHandle,
    TaskRequest, TaskState, TaskStatus, TaskStream,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, mpsc, oneshot, Notify};

pub const ACP_EXECUTOR_KEY: &str = "raxor.acp";

/// How the provider session behind a task was established (§10 R1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionSetupLabel {
    /// Agent advertised `session/resume` and reattached.
    Resumed,
    /// Agent advertised `session/load` and replayed history.
    Loaded,
    /// Fresh `session/new`; bounded history/context was seeded in.
    HistorySeededNewSession,
    /// Fresh `session/new` with no seeded history.
    NewSession,
}

impl SessionSetupLabel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Resumed => "resumed",
            Self::Loaded => "loaded",
            Self::HistorySeededNewSession => "history_seeded_new_session",
            Self::NewSession => "new_session",
        }
    }
    /// True only for a genuine provider-side reattachment.
    pub fn is_resume(self) -> bool {
        matches!(self, Self::Resumed | Self::Loaded)
    }
}

/// Label a session setup from the bridge negotiation record
/// (`sessionSetup`: resume|load|new) plus whether bounded history
/// was transmitted into a fresh session.
pub fn label_session_setup(negotiated_setup: &str, history_seeded: bool) -> SessionSetupLabel {
    match negotiated_setup {
        "resume" => SessionSetupLabel::Resumed,
        "load" => SessionSetupLabel::Loaded,
        _ if history_seeded => SessionSetupLabel::HistorySeededNewSession,
        _ => SessionSetupLabel::NewSession,
    }
}

/// Driver failure, mapped onto the terminal executor event payload
/// so the caller reconstructs its own failure type exactly.
#[derive(Debug, Clone, PartialEq)]
pub struct DriverFailure {
    pub error_class: String,
    pub message: String,
    pub retryable: bool,
}

impl DriverFailure {
    pub fn new(
        error_class: impl Into<String>,
        message: impl Into<String>,
        retryable: bool,
    ) -> Self {
        Self {
            error_class: error_class.into(),
            message: message.into(),
            retryable,
        }
    }
}

/// One ACP prompt execution. Production: the workflow agent-task
/// driver wrapping `bridge::ensure_session_with_cwd` +
/// `session/prompt`. Tests: fake ACP drivers.
pub type AcpDriverFn =
    Arc<dyn Fn(DriverContext) -> BoxFuture<'static, Result<Value, DriverFailure>> + Send + Sync>;

struct EntryState {
    request: TaskRequest,
    handle: TaskHandle,
    state: TaskState,
    events: Vec<ExecutorEvent>,
    next_sequence: u64,
    pending_gates: HashMap<String, oneshot::Sender<GateDecision>>,
    detail: Option<String>,
    child_task_ids: Vec<String>,
}

struct TaskEntry {
    inner: Mutex<EntryState>,
    tx: broadcast::Sender<ExecutorEvent>,
    cancelled: AtomicBool,
    cancel_notify: Notify,
    join: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl TaskEntry {
    fn emit(&self, kind: ExecutorEventKind, payload: Value) -> ExecutorEvent {
        let event = {
            let mut st = self.inner.lock().unwrap();
            st.next_sequence += 1;
            let event = ExecutorEvent {
                cursor: ExecutorCursor {
                    sequence: st.next_sequence,
                },
                task_id: st.request.task_id.clone(),
                kind,
                payload,
            };
            st.events.push(event.clone());
            event
        };
        let _ = self.tx.send(event.clone());
        event
    }

    fn set_state(&self, state: TaskState, detail: Option<String>) {
        let mut st = self.inner.lock().unwrap();
        if st.state.is_terminal() {
            return;
        }
        st.state = state;
        if detail.is_some() {
            st.detail = detail;
        }
    }

    fn state(&self) -> TaskState {
        self.inner.lock().unwrap().state
    }
}

/// Driver-facing context: emit normalized events, observe
/// cancellation, park on gates, report the bound provider session.
#[derive(Clone)]
pub struct DriverContext {
    entry: Arc<TaskEntry>,
    pub request: TaskRequest,
}

impl DriverContext {
    pub fn emit(&self, kind: ExecutorEventKind, payload: Value) {
        self.entry.emit(kind, payload);
    }

    pub fn is_cancelled(&self) -> bool {
        self.entry.cancelled.load(Ordering::SeqCst)
    }

    /// Resolves when cancellation is requested via the adapter.
    pub async fn cancelled(&self) {
        loop {
            if self.is_cancelled() {
                return;
            }
            self.entry.cancel_notify.notified().await;
        }
    }

    /// Record the provider session this driver bound, with its
    /// setup label, on the handle + a Progress event. The
    /// checkpoint ref is opaque adapter data (`v1:`-versioned),
    /// never a canonical RAXOR key.
    pub fn bind_session(
        &self,
        session_record_id: &str,
        provider_session_id: &str,
        label: SessionSetupLabel,
        workspace_id: Option<&str>,
        worktree_id: Option<&str>,
    ) {
        {
            let mut st = self.entry.inner.lock().unwrap();
            st.handle.checkpoint_ref = Some(format!("v1:acp-session-record:{session_record_id}"));
            if !provider_session_id.is_empty() {
                st.handle.provider_session_id = Some(provider_session_id.to_string());
            }
        }
        self.emit(
            ExecutorEventKind::Progress,
            json!({
                "session_record_id": session_record_id,
                "provider_session_id": provider_session_id,
                "session_setup": label.as_str(),
                "session_resumed": label.is_resume(),
                "workspace_id": workspace_id,
                "worktree_id": worktree_id,
            }),
        );
    }

    pub fn add_child(&self, child_task_id: &str) {
        let mut st = self.entry.inner.lock().unwrap();
        if !st.child_task_ids.iter().any(|c| c == child_task_id) {
            st.child_task_ids.push(child_task_id.to_string());
        }
        drop(st);
        self.emit(
            ExecutorEventKind::ChildStarted,
            json!({"child_task_id": child_task_id}),
        );
    }

    /// Register a pending gate and return a receiver for the
    /// server-authorized decision. The durable gate row must be
    /// persisted by the caller before/around this; `resume_gate`
    /// only wakes the driver. State parks at `WaitingGate` and
    /// attach streams close, per the R0 contract.
    pub fn register_gate(&self, gate_id: &str, kind: &str) -> oneshot::Receiver<GateDecision> {
        let (tx, rx) = oneshot::channel();
        {
            let mut st = self.entry.inner.lock().unwrap();
            st.pending_gates.insert(gate_id.to_string(), tx);
            if !st.state.is_terminal() {
                st.state = TaskState::WaitingGate;
            }
        }
        self.emit(
            ExecutorEventKind::GateRequested,
            json!({"gate_id": gate_id, "kind": kind}),
        );
        rx
    }

    /// Drop a pending gate without a decision (driver settled via
    /// its durable poll; a later route wake-up then correctly
    /// reports UnknownGate instead of emitting a spurious resume).
    pub fn clear_gate(&self, gate_id: &str) {
        self.entry
            .inner
            .lock()
            .unwrap()
            .pending_gates
            .remove(gate_id);
    }

    /// Park until `resume_gate` delivers a decision (or the task
    /// is cancelled). Used by drivers without a durable poll.
    pub async fn wait_gate(
        &self,
        gate_id: &str,
        kind: &str,
    ) -> Result<GateDecision, DriverFailure> {
        let mut rx = self.register_gate(gate_id, kind);
        tokio::select! {
            decision = &mut rx => decision.map_err(|_| DriverFailure::new(
                "gate_lost", "gate channel closed before a decision", false)),
            _ = self.cancelled() => Err(DriverFailure::new(
                "cancelled", "cancelled while waiting on a gate", false)),
        }
    }
}

/// The R1 adapter. Clone shares one registry, so the workflow
/// worker, gate-decision routes, and cancel route all address the
/// same live tasks.
#[derive(Clone, Default)]
pub struct AcpTaskExecutor {
    tasks: Arc<Mutex<HashMap<String, Arc<TaskEntry>>>>,
    /// Driver bound for `TaskExecutor::start` (fake ACP in tests).
    /// Production supplies a per-task driver via
    /// [`Self::start_with_driver`] because the driver captures the
    /// workflow claim/context.
    bound_driver: Option<AcpDriverFn>,
}

impl std::fmt::Debug for AcpTaskExecutor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AcpTaskExecutor")
            .field("tasks", &self.tasks.lock().unwrap().len())
            .finish_non_exhaustive()
    }
}

impl AcpTaskExecutor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_driver(driver: AcpDriverFn) -> Self {
        Self {
            tasks: Arc::default(),
            bound_driver: Some(driver),
        }
    }

    /// Same live registry, different bound driver (R2 subagent
    /// dispatch: children share the server registry so gate
    /// resume/cancel routes address them like any agent task).
    pub fn with_bound_driver(&self, driver: AcpDriverFn) -> Self {
        Self {
            tasks: self.tasks.clone(),
            bound_driver: Some(driver),
        }
    }

    fn entry(&self, task_id: &str) -> ExecutorResult<Arc<TaskEntry>> {
        self.tasks
            .lock()
            .unwrap()
            .get(task_id)
            .cloned()
            .ok_or_else(|| {
                ExecutorError::new(
                    ExecutorErrorCode::UnknownTask,
                    format!(
                        "task {task_id} is not live in this process \
                         (unknown or pre-restart; reconcile durably, \
                         do not silently restart)"
                    ),
                )
            })
    }

    /// Start a task with an explicit driver. Idempotent: the same
    /// task id + idempotency key returns the existing handle and
    /// never spawns a second driver (no duplicate side effect).
    pub fn start_with_driver(
        &self,
        request: TaskRequest,
        driver: AcpDriverFn,
    ) -> ExecutorResult<TaskHandle> {
        // Workspace binding is pinned in the request; a context
        // package claiming a different workspace is a caller bug,
        // rejected before any effect.
        if let (Some(want), Some(got)) = (
            request.workspace_id.as_deref(),
            request.context_package["workspace_id"].as_str(),
        ) {
            if want != got {
                return Err(ExecutorError::new(
                    ExecutorErrorCode::InvalidRequest,
                    format!("workspace binding mismatch: request {want}, context {got}"),
                ));
            }
        }
        if request.task_id.trim().is_empty() || request.idempotency_key.trim().is_empty() {
            return Err(ExecutorError::new(
                ExecutorErrorCode::InvalidRequest,
                "task_id and idempotency_key are required",
            ));
        }
        let handle = TaskHandle {
            task_id: request.task_id.clone(),
            executor_key: ACP_EXECUTOR_KEY.into(),
            checkpoint_ref: None,
            provider_session_id: None,
        };
        let entry = {
            let mut tasks = self.tasks.lock().unwrap();
            if let Some(existing) = tasks.get(&request.task_id) {
                let st = existing.inner.lock().unwrap();
                if st.request.idempotency_key == request.idempotency_key {
                    return Ok(st.handle.clone());
                }
                return Err(ExecutorError::new(
                    ExecutorErrorCode::InvalidRequest,
                    format!(
                        "task {} already started with a different idempotency key",
                        request.task_id
                    ),
                ));
            }
            let (tx, _) = broadcast::channel(256);
            let entry = Arc::new(TaskEntry {
                inner: Mutex::new(EntryState {
                    request: request.clone(),
                    handle: handle.clone(),
                    state: TaskState::Running,
                    events: Vec::new(),
                    next_sequence: 0,
                    pending_gates: HashMap::new(),
                    detail: None,
                    child_task_ids: Vec::new(),
                }),
                tx,
                cancelled: AtomicBool::new(false),
                cancel_notify: Notify::new(),
                join: Mutex::new(None),
            });
            tasks.insert(request.task_id.clone(), entry.clone());
            entry
        };
        entry.emit(
            ExecutorEventKind::Started,
            json!({
                "executor_key": ACP_EXECUTOR_KEY,
                "profile_id": request.profile_id,
                "profile_revision": request.profile_revision,
                "workspace_id": request.workspace_id,
                "worktree_id": request.worktree_id,
                "parent_task_id": request.parent_task_id,
                "depth": request.depth,
                "capabilities": request.capabilities,
            }),
        );
        let ctx = DriverContext {
            entry: entry.clone(),
            request: request.clone(),
        };
        let deadline_ms = request.deadline_ms;
        let task_entry = entry.clone();
        let join = tokio::spawn(async move {
            let outcome = driver(ctx).await;
            if task_entry.state().is_terminal() {
                return; // deadline abort already settled it
            }
            match outcome {
                Ok(output) => {
                    task_entry.set_state(TaskState::Completed, None);
                    task_entry.emit(ExecutorEventKind::Completed, json!({"output": output}));
                }
                Err(failure) => {
                    let (state, kind) = match failure.error_class.as_str() {
                        "cancelled" => (TaskState::Cancelled, ExecutorEventKind::Cancelled),
                        "timeout" => (TaskState::TimedOut, ExecutorEventKind::TimedOut),
                        _ => (TaskState::Failed, ExecutorEventKind::Failed),
                    };
                    task_entry.set_state(state, Some(failure.message.clone()));
                    task_entry.emit(
                        kind,
                        json!({
                            "error_class": failure.error_class,
                            "message": failure.message,
                            "retryable": failure.retryable,
                        }),
                    );
                }
            }
        });
        *entry.join.lock().unwrap() = Some(join);
        if let Some(deadline_ms) = deadline_ms {
            let entry = entry.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(deadline_ms)).await;
                if entry.state().is_terminal() {
                    return;
                }
                // Deadline: request cancellation, give the driver a
                // bounded grace to confirm, then abort and settle
                // TimedOut — never claim the agent stopped cleanly.
                entry.cancelled.store(true, Ordering::SeqCst);
                entry.cancel_notify.notify_waiters();
                let grace = std::time::Duration::from_millis(deadline_ms.clamp(50, 2_000));
                tokio::time::sleep(grace).await;
                if entry.state().is_terminal() {
                    return;
                }
                if let Some(join) = entry.join.lock().unwrap().take() {
                    join.abort();
                }
                entry.set_state(
                    TaskState::TimedOut,
                    Some(format!(
                        "deadline {deadline_ms}ms exceeded; driver did not \
                         confirm termination within grace"
                    )),
                );
                entry.emit(
                    ExecutorEventKind::TimedOut,
                    json!({
                        "error_class": "timeout",
                        "message": format!("agent task timed out after {deadline_ms}ms"),
                        "retryable": false,
                        "termination_confirmed": false,
                    }),
                );
            });
        }
        Ok(handle)
    }

    /// Resume a gate by gate id alone (gate-decision routes know
    /// the gate, not necessarily the task). Best-effort wake-up:
    /// `UnknownGate` means no live driver is parked on it; the
    /// durable decision still stands and reconciliation applies.
    pub fn resume_gate_by_id(&self, decision: GateDecision) -> ExecutorResult<()> {
        let entries: Vec<Arc<TaskEntry>> = self.tasks.lock().unwrap().values().cloned().collect();
        for entry in entries {
            let task_id = entry.inner.lock().unwrap().request.task_id.clone();
            let handle = TaskHandle {
                task_id,
                executor_key: ACP_EXECUTOR_KEY.into(),
                checkpoint_ref: None,
                provider_session_id: None,
            };
            match self.resume_gate_inner(&handle, decision.clone()) {
                Ok(()) => return Ok(()),
                Err(e) if e.code == ExecutorErrorCode::UnknownGate => continue,
                Err(e) => return Err(e),
            }
        }
        Err(ExecutorError::new(
            ExecutorErrorCode::UnknownGate,
            format!("no live task is parked on gate {}", decision.gate_id),
        ))
    }

    fn resume_gate_inner(&self, handle: &TaskHandle, decision: GateDecision) -> ExecutorResult<()> {
        // Server-authoritative: the decision must name an actor
        // other than the executor itself (§9.3).
        let decided_by = decision.decided_by.trim();
        if decided_by.is_empty()
            || decided_by == ACP_EXECUTOR_KEY
            || decided_by == handle.task_id
            || decided_by == "executor"
        {
            return Err(ExecutorError::new(
                ExecutorErrorCode::CapabilityDenied,
                "gate decision must name a deciding actor other than the executor",
            ));
        }
        let entry = self.entry(&handle.task_id)?;
        let tx = {
            let mut st = entry.inner.lock().unwrap();
            match st.pending_gates.remove(&decision.gate_id) {
                Some(tx) => {
                    if !st.state.is_terminal() {
                        st.state = TaskState::Running;
                    }
                    tx
                }
                None => {
                    return Err(ExecutorError::new(
                        ExecutorErrorCode::UnknownGate,
                        format!(
                            "task {} is not parked on gate {}",
                            handle.task_id, decision.gate_id
                        ),
                    ))
                }
            }
        };
        entry.emit(
            ExecutorEventKind::GateResumed,
            json!({
                "gate_id": decision.gate_id,
                "outcome": decision.outcome,
                "decided_by": decision.decided_by,
            }),
        );
        // Receiver may have been dropped if the driver settled via
        // its durable poll first; the decision is recorded either
        // way in the event above.
        let _ = tx.send(decision);
        Ok(())
    }

    /// Cancel by task id (workflow cancel route). Idempotent for
    /// terminal tasks; unknown ids are a typed error the caller
    /// may ignore when the durable record is authoritative.
    pub fn cancel_task(&self, task_id: &str, reason: CancelReason) -> ExecutorResult<()> {
        let handle = TaskHandle {
            task_id: task_id.into(),
            executor_key: ACP_EXECUTOR_KEY.into(),
            checkpoint_ref: None,
            provider_session_id: None,
        };
        self.cancel_inner(&handle, reason)
    }

    fn cancel_inner(&self, handle: &TaskHandle, reason: CancelReason) -> ExecutorResult<()> {
        let entry = self.entry(&handle.task_id)?;
        if entry.state().is_terminal() {
            return Ok(());
        }
        entry.cancelled.store(true, Ordering::SeqCst);
        entry.cancel_notify.notify_waiters();
        entry.set_state(TaskState::Cancelling, Some(format!("{reason:?}")));
        entry.emit(
            ExecutorEventKind::Progress,
            json!({"cancellation_requested": true, "reason": reason}),
        );
        Ok(())
    }
}

impl TaskExecutor for AcpTaskExecutor {
    fn executor_key(&self) -> &str {
        ACP_EXECUTOR_KEY
    }

    fn start<'a>(&'a self, request: TaskRequest) -> BoxFuture<'a, ExecutorResult<TaskHandle>> {
        Box::pin(async move {
            match &self.bound_driver {
                Some(driver) => self.start_with_driver(request, driver.clone()),
                None => Err(ExecutorError::new(
                    ExecutorErrorCode::InvalidRequest,
                    "ACP executor has no bound driver; use start_with_driver",
                )),
            }
        })
    }

    fn attach<'a>(
        &'a self,
        handle: TaskHandle,
        after: Option<ExecutorCursor>,
    ) -> BoxFuture<'a, ExecutorResult<TaskStream>> {
        Box::pin(async move {
            let entry = self.entry(&handle.task_id)?;
            let after_seq = after.map(|c| c.sequence).unwrap_or(0);
            // Subscribe before snapshotting replay so no live event
            // is lost between replay and live forwarding; dedupe by
            // cursor sequence.
            let mut live = entry.tx.subscribe();
            let replay: Vec<ExecutorEvent> = {
                let st = entry.inner.lock().unwrap();
                st.events
                    .iter()
                    .filter(|e| e.cursor.sequence > after_seq)
                    .cloned()
                    .collect()
            };
            let (tx, rx) = mpsc::channel::<ExecutorEvent>(256);
            tokio::spawn(async move {
                let mut sent_up_to = after_seq;
                for event in replay {
                    sent_up_to = event.cursor.sequence;
                    let terminal = event.kind.is_terminal();
                    let gate_parked = event.kind == ExecutorEventKind::GateRequested;
                    if tx.send(event).await.is_err() {
                        return;
                    }
                    if terminal || gate_parked {
                        return;
                    }
                }
                loop {
                    match live.recv().await {
                        Ok(event) => {
                            if event.cursor.sequence <= sent_up_to {
                                continue;
                            }
                            sent_up_to = event.cursor.sequence;
                            let terminal = event.kind.is_terminal();
                            let gate_parked = event.kind == ExecutorEventKind::GateRequested;
                            if tx.send(event).await.is_err() {
                                return;
                            }
                            if terminal || gate_parked {
                                return;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            // Replay from the durable in-entry log.
                            let missed: Vec<ExecutorEvent> = {
                                let st = entry.inner.lock().unwrap();
                                st.events
                                    .iter()
                                    .filter(|e| e.cursor.sequence > sent_up_to)
                                    .cloned()
                                    .collect()
                            };
                            for event in missed {
                                sent_up_to = event.cursor.sequence;
                                let terminal = event.kind.is_terminal();
                                let gate_parked = event.kind == ExecutorEventKind::GateRequested;
                                if tx.send(event).await.is_err() {
                                    return;
                                }
                                if terminal || gate_parked {
                                    return;
                                }
                            }
                            if entry.state().is_terminal() {
                                return;
                            }
                        }
                        Err(broadcast::error::RecvError::Closed) => return,
                    }
                }
            });
            Ok(TaskStream::from_receiver(rx))
        })
    }

    fn cancel<'a>(
        &'a self,
        handle: TaskHandle,
        reason: CancelReason,
    ) -> BoxFuture<'a, ExecutorResult<()>> {
        Box::pin(async move { self.cancel_inner(&handle, reason) })
    }

    fn inspect<'a>(&'a self, handle: TaskHandle) -> BoxFuture<'a, ExecutorResult<TaskStatus>> {
        Box::pin(async move {
            let entry = self.entry(&handle.task_id)?;
            let st = entry.inner.lock().unwrap();
            Ok(TaskStatus {
                task_id: handle.task_id,
                state: st.state,
                cursor: ExecutorCursor {
                    sequence: st.next_sequence,
                },
                detail: st.detail.clone(),
                child_task_ids: st.child_task_ids.clone(),
            })
        })
    }

    fn resume_gate<'a>(
        &'a self,
        handle: TaskHandle,
        decision: GateDecision,
    ) -> BoxFuture<'a, ExecutorResult<()>> {
        Box::pin(async move { self.resume_gate_inner(&handle, decision) })
    }
}

/// Convenience for callers collecting a task to its terminal
/// event through attach/cursor semantics (re-attaching after gate
/// parks, per the R0 contract).
pub async fn collect_terminal(
    executor: &AcpTaskExecutor,
    handle: &TaskHandle,
) -> ExecutorResult<ExecutorEvent> {
    let mut after: Option<ExecutorCursor> = None;
    loop {
        let mut stream = executor.attach(handle.clone(), after).await?;
        while let Some(event) = stream.next().await {
            after = Some(event.cursor);
            if event.kind.is_terminal() {
                return Ok(event);
            }
        }
        // Stream closed on a gate park: wait until the task leaves
        // WaitingGate (decision route resumed it) or settles.
        loop {
            let status = executor.inspect(handle.clone()).await?;
            if status.state.is_terminal() {
                // Terminal event is after our cursor; re-attach.
                break;
            }
            if status.state != TaskState::WaitingGate {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    }
}

pub fn gate_outcome_label(outcome: GateOutcome) -> &'static str {
    match outcome {
        GateOutcome::Approved => "approved",
        GateOutcome::Denied => "denied",
        GateOutcome::Answered => "answered",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use raxor_execution::ExecutorEventKind as K;
    use std::sync::atomic::AtomicUsize;

    fn request(task_id: &str) -> TaskRequest {
        let mut req = TaskRequest::new(task_id, "conv-1");
        req.profile_id = "default".into();
        req.profile_revision = Some(3);
        req.workspace_id = Some("ws-1".into());
        req.instruction = "do the thing".into();
        req
    }

    fn driver<F, Fut>(f: F) -> AcpDriverFn
    where
        F: Fn(DriverContext) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<Value, DriverFailure>> + Send + 'static,
    {
        Arc::new(move |ctx| Box::pin(f(ctx)))
    }

    #[tokio::test]
    async fn fake_acp_lifecycle_start_stream_tool_complete() {
        let exec = AcpTaskExecutor::with_driver(driver(|ctx| async move {
            ctx.bind_session(
                "sess-rec-1",
                "acp-sess-1",
                SessionSetupLabel::HistorySeededNewSession,
                Some("ws-1"),
                None,
            );
            ctx.emit(K::ToolCall, json!({"tool_call_id": "tc1", "title": "read"}));
            ctx.emit(
                K::ToolResult,
                json!({"tool_call_id": "tc1", "status": "completed"}),
            );
            Ok(json!({"text": "done", "stop_reason": "end_turn"}))
        }));
        let handle = exec.start(request("t1")).await.unwrap();
        assert_eq!(handle.executor_key, ACP_EXECUTOR_KEY);
        let events = exec
            .attach(handle.clone(), None)
            .await
            .unwrap()
            .collect()
            .await;
        let kinds: Vec<K> = events.iter().map(|e| e.kind).collect();
        assert_eq!(
            kinds,
            vec![
                K::Started,
                K::Progress,
                K::ToolCall,
                K::ToolResult,
                K::Completed
            ]
        );
        // Seeded/new session is labelled, never claimed as resumed.
        assert_eq!(
            events[1].payload["session_setup"],
            "history_seeded_new_session"
        );
        assert_eq!(events[1].payload["session_resumed"], false);
        assert_eq!(events[1].payload["workspace_id"], "ws-1");
        assert_eq!(events[4].payload["output"]["text"], "done");
        let status = exec.inspect(handle.clone()).await.unwrap();
        assert_eq!(status.state, TaskState::Completed);
        assert_eq!(status.cursor.sequence, 5);
        // Cursor replay: attach after sequence 3 yields only the tail.
        let tail = exec
            .attach(handle, Some(ExecutorCursor { sequence: 3 }))
            .await
            .unwrap()
            .collect()
            .await;
        assert_eq!(
            tail.iter().map(|e| e.kind).collect::<Vec<_>>(),
            vec![K::ToolResult, K::Completed]
        );
    }

    #[tokio::test]
    async fn gate_parks_stream_and_resume_gate_continues_same_task() {
        let exec = AcpTaskExecutor::with_driver(driver(|ctx| async move {
            let decision = ctx.wait_gate("gate-1", "approval").await?;
            Ok(json!({"outcome": gate_outcome_label(decision.outcome)}))
        }));
        let handle = exec.start(request("t-gate")).await.unwrap();
        // Attach closes at the gate park (R0 contract).
        let first = exec
            .attach(handle.clone(), None)
            .await
            .unwrap()
            .collect()
            .await;
        assert_eq!(first.last().unwrap().kind, K::GateRequested);
        assert_eq!(
            exec.inspect(handle.clone()).await.unwrap().state,
            TaskState::WaitingGate
        );
        // Executor cannot approve its own gate; empty actor neither.
        for bad in ["", ACP_EXECUTOR_KEY, "executor", "t-gate"] {
            let err = exec
                .resume_gate(
                    handle.clone(),
                    GateDecision {
                        gate_id: "gate-1".into(),
                        outcome: GateOutcome::Approved,
                        decided_by: bad.into(),
                        payload: json!({}),
                    },
                )
                .await
                .unwrap_err();
            assert_eq!(err.code, ExecutorErrorCode::CapabilityDenied, "{bad}");
        }
        // Wrong gate id is a typed error, task stays parked.
        let err = exec
            .resume_gate(
                handle.clone(),
                GateDecision {
                    gate_id: "nope".into(),
                    outcome: GateOutcome::Approved,
                    decided_by: "operator".into(),
                    payload: json!({}),
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, ExecutorErrorCode::UnknownGate);
        // Server-authorized decision resumes the same task/attempt.
        exec.resume_gate_by_id(GateDecision {
            gate_id: "gate-1".into(),
            outcome: GateOutcome::Approved,
            decided_by: "operator".into(),
            payload: json!({}),
        })
        .unwrap();
        let terminal = collect_terminal(&exec, &handle).await.unwrap();
        assert_eq!(terminal.kind, K::Completed);
        assert_eq!(terminal.payload["output"]["outcome"], "approved");
    }

    #[tokio::test]
    async fn cancel_propagates_to_driver_and_is_idempotent() {
        let exec = AcpTaskExecutor::with_driver(driver(|ctx| async move {
            ctx.cancelled().await;
            Err(DriverFailure::new(
                "cancelled",
                "session/cancel confirmed",
                false,
            ))
        }));
        let handle = exec.start(request("t-cancel")).await.unwrap();
        exec.cancel(handle.clone(), CancelReason::UserRequested)
            .await
            .unwrap();
        let terminal = collect_terminal(&exec, &handle).await.unwrap();
        assert_eq!(terminal.kind, K::Cancelled);
        assert_eq!(
            exec.inspect(handle.clone()).await.unwrap().state,
            TaskState::Cancelled
        );
        // Idempotent on terminal; typed error on unknown.
        exec.cancel(handle, CancelReason::UserRequested)
            .await
            .unwrap();
        let err = exec
            .cancel_task("ghost", CancelReason::Shutdown)
            .unwrap_err();
        assert_eq!(err.code, ExecutorErrorCode::UnknownTask);
    }

    #[tokio::test]
    async fn idempotent_start_never_spawns_second_driver() {
        let runs = Arc::new(AtomicUsize::new(0));
        let counter = runs.clone();
        let exec = AcpTaskExecutor::with_driver(driver(move |_ctx| {
            let counter = counter.clone();
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(std::time::Duration::from_millis(30)).await;
                Ok(json!({"text": "once"}))
            }
        }));
        let h1 = exec.start(request("t-idem")).await.unwrap();
        let h2 = exec.start(request("t-idem")).await.unwrap();
        assert_eq!(h1.task_id, h2.task_id);
        let mut other = request("t-idem");
        other.idempotency_key = "different".into();
        assert_eq!(
            exec.start(other).await.unwrap_err().code,
            ExecutorErrorCode::InvalidRequest
        );
        collect_terminal(&exec, &h1).await.unwrap();
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn deadline_times_out_unresponsive_driver() {
        let exec = AcpTaskExecutor::with_driver(driver(|_ctx| async move {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            Ok(json!({}))
        }));
        let mut req = request("t-deadline");
        req.deadline_ms = Some(60);
        let handle = exec.start(req).await.unwrap();
        let terminal = collect_terminal(&exec, &handle).await.unwrap();
        assert_eq!(terminal.kind, K::TimedOut);
        assert_eq!(terminal.payload["termination_confirmed"], false);
        assert_eq!(
            exec.inspect(handle).await.unwrap().state,
            TaskState::TimedOut
        );
    }

    #[tokio::test]
    async fn workspace_binding_mismatch_and_unknown_task_rejected() {
        let exec = AcpTaskExecutor::with_driver(driver(|_ctx| async move { Ok(json!({})) }));
        let mut req = request("t-ws");
        req.context_package = json!({"workspace_id": "ws-other"});
        assert_eq!(
            exec.start(req).await.unwrap_err().code,
            ExecutorErrorCode::InvalidRequest
        );
        let ghost = TaskHandle {
            task_id: "ghost".into(),
            executor_key: ACP_EXECUTOR_KEY.into(),
            checkpoint_ref: None,
            provider_session_id: None,
        };
        assert_eq!(
            exec.inspect(ghost.clone()).await.unwrap_err().code,
            ExecutorErrorCode::UnknownTask
        );
        assert_eq!(
            exec.attach(ghost, None).await.unwrap_err().code,
            ExecutorErrorCode::UnknownTask
        );
    }

    #[test]
    fn session_setup_labels_are_honest() {
        assert_eq!(
            label_session_setup("resume", false),
            SessionSetupLabel::Resumed
        );
        assert_eq!(label_session_setup("load", true), SessionSetupLabel::Loaded);
        assert_eq!(
            label_session_setup("new", true),
            SessionSetupLabel::HistorySeededNewSession
        );
        assert_eq!(
            label_session_setup("new", false),
            SessionSetupLabel::NewSession
        );
        assert!(!label_session_setup("new", true).is_resume());
    }
}
