//! RAXOR-owned execution contracts (WORKFLOW-ADR §9.3, Wave R0).
//!
//! Boundary between the deterministic workflow engine / server and
//! anything that executes semantic or tool work: ACP agent adapters,
//! a future RIGA adapter, local-model executors, deterministic
//! handlers. Rules frozen in R0, before any RIGA code moves:
//!
//! - All boundary types are serializable and durable. RAXOR's
//!   `task_id` and lifecycle are canonical; provider session ids and
//!   executor checkpoints are opaque adapter data
//!   ([`TaskHandle::checkpoint_ref`] is a versioned reference, never
//!   a RIGA/ACP state-store primary key).
//! - No UI, database, or persistence ownership in this crate. The
//!   server implements adapters and connects contracts to stores,
//!   ACP, worker loops, approvals, and OS telemetry.
//! - An executor may *request* a gate; it cannot approve its own
//!   request. The server persists and authorizes a decision before
//!   calling [`TaskExecutor::resume_gate`]; [`GateDecision`] must
//!   name the deciding actor.
//! - `attach` replays from a stable cursor. If an adapter cannot
//!   resume a live operation after restart it must report a typed
//!   recoverable/unknown state — never silently restart a side
//!   effect ([`ExecutorErrorCode::UnknownEffect`]).
//! - Unknown measurements stay unknown: `None`, never zero
//!   ([`ResourceSample`], [`UsageRecord`]).
//!
//! Traits return boxed futures instead of using `async-trait`, so
//! the crate adds no dependency beyond serde/tokio.

pub mod admission;
pub mod fake;
pub mod local_model;
pub mod resource;
pub mod timing;
pub mod usage;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::future::Future;
use std::pin::Pin;

pub const EXECUTION_SCHEMA_VERSION: &str = "raxor.execution.v1";

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Side-effect class of a handler/tool (mirrors
/// `raxor_workflow::template::EffectClass`; duplicated here so this
/// crate stays dependency-light — adapters map 1:1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectClass {
    Pure,
    LocalIdempotent,
    ExternalNonIdempotent,
}

// ---------- errors ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutorErrorCode {
    UnknownTask,
    UnknownGate,
    InvalidRequest,
    CapabilityDenied,
    Timeout,
    Cancelled,
    /// The operation may have produced an external effect whose
    /// outcome is unknown; reconcile, never blindly replay (§12).
    UnknownEffect,
    /// Adapter cannot rehydrate this handle (e.g. after restart);
    /// caller decides recovery explicitly.
    NotResumable,
    Internal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{code:?}: {message}")]
pub struct ExecutorError {
    pub code: ExecutorErrorCode,
    pub message: String,
    /// True only when the executor proves no external effect
    /// occurred, so a retry cannot duplicate one.
    pub retryable: bool,
}

impl ExecutorError {
    pub fn new(code: ExecutorErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retryable: false,
        }
    }
    pub fn retryable(code: ExecutorErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retryable: true,
        }
    }
}

pub type ExecutorResult<T> = Result<T, ExecutorError>;

// ---------- task executor ----------

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ResourceRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_class: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_estimate_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_vram_estimate_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i32>,
}

/// Immutable task context handed to an executor (§9.3). The context
/// package is explicit and bounded by the caller; an executor must
/// not imply the agent saw transcript content outside it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskRequest {
    pub schema_version: String,
    pub task_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transition_execution_id: Option<String>,
    pub conversation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_task_id: Option<String>,
    /// Nesting depth (0 = top-level); adapters enforce bounds.
    #[serde(default)]
    pub depth: u32,
    pub profile_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_revision: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_id: Option<String>,
    pub instruction: String,
    /// Bounded context package (params/tokens/history per policy).
    #[serde(default)]
    pub context_package: Value,
    /// Capability grants the server authorized for this task.
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub resource_request: ResourceRequest,
    /// Hard deadline from start; expiry is `TimedOut`, not success.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_ms: Option<u64>,
    pub idempotency_key: String,
}

impl TaskRequest {
    pub fn new(task_id: impl Into<String>, conversation_id: impl Into<String>) -> Self {
        let task_id = task_id.into();
        Self {
            schema_version: EXECUTION_SCHEMA_VERSION.into(),
            idempotency_key: format!("task:{task_id}"),
            task_id,
            workflow_run_id: None,
            transition_execution_id: None,
            conversation_id: conversation_id.into(),
            parent_task_id: None,
            depth: 0,
            profile_id: "default".into(),
            profile_revision: None,
            workspace_id: None,
            worktree_id: None,
            instruction: String::new(),
            context_package: Value::Null,
            capabilities: vec![],
            resource_request: ResourceRequest::default(),
            deadline_ms: None,
        }
    }
}

/// Durable handle to a started task. `checkpoint_ref` is opaque,
/// versioned adapter data (e.g. `acp-session:<id>`); it is never a
/// canonical RAXOR key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskHandle {
    pub task_id: String,
    pub executor_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_session_id: Option<String>,
}

/// Stable replay cursor over one task's event stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ExecutorCursor {
    pub sequence: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutorEventKind {
    Started,
    Progress,
    ToolCall,
    ToolResult,
    GateRequested,
    GateResumed,
    ChildStarted,
    ChildCompleted,
    ChildFailed,
    ChildCancelled,
    Usage,
    RetryRequested,
    Completed,
    Failed,
    Cancelled,
    TimedOut,
}

impl ExecutorEventKind {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Cancelled | Self::TimedOut
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExecutorEvent {
    pub cursor: ExecutorCursor,
    pub task_id: String,
    pub kind: ExecutorEventKind,
    #[serde(default)]
    pub payload: Value,
}

/// Replay + live event stream for one task. The stream closes when
/// the task reaches a terminal state or parks on a gate; callers
/// re-`attach` with the last cursor after `resume_gate`.
pub struct TaskStream {
    rx: tokio::sync::mpsc::Receiver<ExecutorEvent>,
}

impl std::fmt::Debug for TaskStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskStream").finish_non_exhaustive()
    }
}

impl TaskStream {
    pub fn from_receiver(rx: tokio::sync::mpsc::Receiver<ExecutorEvent>) -> Self {
        Self { rx }
    }
    pub async fn next(&mut self) -> Option<ExecutorEvent> {
        self.rx.recv().await
    }
    /// Drain to close (terminal or gate-parked).
    pub async fn collect(mut self) -> Vec<ExecutorEvent> {
        let mut out = Vec::new();
        while let Some(ev) = self.next().await {
            out.push(ev);
        }
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Queued,
    Running,
    WaitingGate,
    Cancelling,
    Completed,
    Failed,
    Cancelled,
    TimedOut,
    /// Adapter cannot determine state (e.g. lost after restart).
    Unknown,
}

impl TaskState {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Cancelled | Self::TimedOut
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskStatus {
    pub task_id: String,
    pub state: TaskState,
    pub cursor: ExecutorCursor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Child task ids spawned by this task, if the adapter tracks
    /// them (bounded fan-out is a server policy, §10 R2).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub child_task_ids: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CancelReason {
    UserRequested,
    ParentCancelled,
    Timeout,
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateOutcome {
    Approved,
    Denied,
    Answered,
}

/// A gate decision the *server* authorized and persisted before
/// calling `resume_gate`. `decided_by` is mandatory: an executor
/// cannot approve its own request (§9.3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GateDecision {
    pub gate_id: String,
    pub outcome: GateOutcome,
    pub decided_by: String,
    #[serde(default)]
    pub payload: Value,
}

/// Asynchronous semantic task executor (ACP adapter, future RIGA
/// adapter, local model). Deterministic handlers are separate
/// ([`DeterministicHandler`]).
pub trait TaskExecutor: Send + Sync {
    fn executor_key(&self) -> &str;
    fn start<'a>(&'a self, request: TaskRequest) -> BoxFuture<'a, ExecutorResult<TaskHandle>>;
    /// Replay events after `after` (all when `None`), then live
    /// events until terminal or gate-parked.
    fn attach<'a>(
        &'a self,
        handle: TaskHandle,
        after: Option<ExecutorCursor>,
    ) -> BoxFuture<'a, ExecutorResult<TaskStream>>;
    /// Idempotent for terminal tasks. Cancellation propagates to
    /// active children.
    fn cancel<'a>(
        &'a self,
        handle: TaskHandle,
        reason: CancelReason,
    ) -> BoxFuture<'a, ExecutorResult<()>>;
    fn inspect<'a>(&'a self, handle: TaskHandle) -> BoxFuture<'a, ExecutorResult<TaskStatus>>;
    /// Resume a gate-parked task with a server-authorized decision.
    /// The resumed stream continues the same task/attempt.
    fn resume_gate<'a>(
        &'a self,
        handle: TaskHandle,
        decision: GateDecision,
    ) -> BoxFuture<'a, ExecutorResult<()>>;
}

// ---------- tool executor ----------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub effect_class: EffectClass,
    pub input_schema: Value,
    pub supports_cancel: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolRequest {
    pub tool_call_id: String,
    pub task_id: String,
    pub tool_name: String,
    #[serde(default)]
    pub arguments: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Server-authorized capabilities; the executor must deny work
    /// outside them (RAXOR policy is authoritative, §10.1).
    #[serde(default)]
    pub capabilities: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCallState {
    Completed,
    Failed,
    Denied,
    TimedOut,
    Cancelled,
    UnknownEffect,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolResult {
    pub tool_call_id: String,
    pub state: ToolCallState,
    #[serde(default)]
    pub output: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub trait ToolExecutor: Send + Sync {
    fn tools(&self) -> Vec<ToolSpec>;
    fn execute<'a>(&'a self, request: ToolRequest) -> BoxFuture<'a, ExecutorResult<ToolResult>>;
}

// ---------- deterministic handler ----------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HandlerSpec {
    pub handler_key: String,
    pub schema_version: u32,
    pub input_schema: Value,
    pub output_schema: Value,
    pub effect_class: EffectClass,
    pub supports_cancel: bool,
    pub retryable_error_classes: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HandlerContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_run_id: Option<String>,
    #[serde(default)]
    pub params: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{error_class}: {message}")]
pub struct HandlerFailure {
    pub error_class: String,
    pub message: String,
    pub retryable: bool,
}

/// Registered deterministic handler (§6.3). Bounded async for local
/// I/O; does not own scheduling, persistence, or retries. Its
/// effect class decides replay-safety / reconciliation duties.
pub trait DeterministicHandler: Send + Sync {
    fn spec(&self) -> HandlerSpec;
    fn execute<'a>(
        &'a self,
        input: Value,
        context: HandlerContext,
    ) -> BoxFuture<'a, Result<Value, HandlerFailure>>;
}

// ---------- resource monitor ----------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceScope {
    ServerProcess,
    /// Only when the sampler can safely identify the process tree;
    /// never label server RSS as task RSS (§10 R4).
    ChildPidTree {
        root_pid: u32,
    },
    Task {
        task_id: String,
    },
    /// Host-wide environment sample; never task-attributable.
    #[serde(alias = "system")]
    HostSystem,
    Gpu {
        device_index: u32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SampleValidity {
    Valid,
    /// Sensor unsupported/unavailable: fields stay `None`.
    Unknown,
    Stale,
}

/// One resource sample. Unsupported sensors are `None` — zero never
/// means "not measured" (§11.2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResourceSample {
    pub scope: ResourceScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_run_id: Option<String>,
    /// RFC 3339 wall-clock audit timestamp.
    pub sampled_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sampled_at_ms: Option<u64>,
    pub source: String,
    pub validity: SampleValidity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_time_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rss_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_rss_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_available_memory_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_util_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vram_used_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vram_available_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_load_state: Option<String>,
    /// Child-pid-tree samples: true when the tree could not be
    /// fully identified/sampled (§11.2 partial coverage).
    #[serde(default)]
    pub partial_coverage: bool,
}

impl ResourceSample {
    pub fn unknown(scope: ResourceScope, sampled_at: impl Into<String>, source: &str) -> Self {
        Self {
            scope,
            task_id: None,
            workflow_run_id: None,
            sampled_at: sampled_at.into(),
            sampled_at_ms: None,
            source: source.into(),
            validity: SampleValidity::Unknown,
            cpu_time_ms: None,
            cpu_percent: None,
            rss_bytes: None,
            peak_rss_bytes: None,
            system_available_memory_bytes: None,
            gpu_util_percent: None,
            vram_used_bytes: None,
            vram_available_bytes: None,
            model_load_state: None,
            partial_coverage: false,
        }
    }
}

pub trait ResourceMonitor: Send + Sync {
    fn sample<'a>(&'a self, scope: ResourceScope) -> BoxFuture<'a, ExecutorResult<ResourceSample>>;
}

// ---------- usage recorder ----------

/// Accounting provenance (RIGA usage semantics, §10.1/R3): preserve
/// the source, never invent totals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountingSource {
    ProviderReported,
    TokenizerCounted,
    Estimated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageCompleteness {
    Complete,
    Partial,
    Unknown,
}

/// Whether a record is one request's delta or a cumulative /
/// occupancy snapshot. Snapshots are never summed as deltas
/// (§10 R3): aggregation reports the latest snapshot separately.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageSemantics {
    #[default]
    Delta,
    Snapshot,
}

/// One provider/model request's usage, keyed to RAXOR task/run.
/// `usage_id` is the idempotency key: recording the same record
/// twice is a no-op duplicate. Missing counts stay `None` and
/// completeness says so. Field semantics adapted from RIGA
/// `usage.rs` (see `usage` module provenance); identity is
/// RAXOR-owned (task / provider run / workflow run / template /
/// conversation), never a RIGA session id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageRecord {
    pub usage_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// Provider (ACP) run id, when the request ran under one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_template_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    /// Monotonic request order within the task/run.
    pub request_order: u64,
    /// Wall-clock audit timestamp (unix ms); 0 = not recorded.
    #[serde(default)]
    pub timestamp_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_tokens: Option<u64>,
    /// Snapshot semantics only: context occupancy as reported
    /// (ACP `usage_update` used/size). Never an input-token delta.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_used_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_size_tokens: Option<u64>,
    /// As reported only; RAXOR has no pricing table and never
    /// derives cost. On snapshot records this is cumulative.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_amount: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_currency: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_budget: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_budget: Option<u32>,
    #[serde(default)]
    pub semantics: UsageSemantics,
    pub accounting_source: AccountingSource,
    pub completeness: UsageCompleteness,
}

impl UsageRecord {
    /// A delta record with unknown counts; fill in what the
    /// provider actually reported, then `usage::normalize`.
    pub fn new(usage_id: impl Into<String>) -> Self {
        Self {
            usage_id: usage_id.into(),
            task_id: None,
            run_id: None,
            workflow_run_id: None,
            workflow_template_id: None,
            conversation_id: None,
            request_order: 0,
            timestamp_ms: 0,
            provider_id: None,
            model: None,
            api: None,
            input_tokens: None,
            output_tokens: None,
            cached_tokens: None,
            context_used_tokens: None,
            context_size_tokens: None,
            cost_amount: None,
            cost_currency: None,
            input_budget: None,
            output_budget: None,
            semantics: UsageSemantics::Delta,
            accounting_source: AccountingSource::Estimated,
            completeness: UsageCompleteness::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordOutcome {
    Recorded,
    Duplicate,
}

pub trait UsageRecorder: Send + Sync {
    fn record<'a>(&'a self, record: UsageRecord) -> BoxFuture<'a, ExecutorResult<RecordOutcome>>;
}
