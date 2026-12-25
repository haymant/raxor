//! Deterministic fake executors for contract tests and CI
//! (WORKFLOW-ADR R0 exit: "at least the fake executor passes
//! lifecycle tests"). No provider, network, or persistence: state
//! is in-memory, behavior is scripted per task id or by default.

use crate::*;
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Scripted behavior for [`FakeTaskExecutor`].
#[derive(Debug, Clone, Default)]
pub struct FakeBehavior {
    /// Emit a tool call + result pair.
    pub tool_call: bool,
    /// Spawn one child task (own id, completes with the parent;
    /// parent cancellation cancels it).
    pub spawn_child: bool,
    /// Emit a usage event before completing.
    pub emit_usage: bool,
    /// Park on a gate (`gate-1`) until `resume_gate`.
    pub wait_gate: bool,
    /// Fail with this message instead of completing.
    pub fail_with: Option<String>,
    /// Failure is proven no-effect: emit RetryRequested first.
    pub fail_retryable: bool,
    /// Never finish on its own (cancel/deadline must end it).
    pub hang: bool,
}

struct FakeTask {
    state: TaskState,
    events: Vec<ExecutorEvent>,
    child_task_ids: Vec<String>,
    gate_id: Option<String>,
    behavior: FakeBehavior,
}

#[derive(Default)]
struct Inner {
    tasks: HashMap<String, FakeTask>,
    behaviors: HashMap<String, FakeBehavior>,
}

/// Fake [`TaskExecutor`] implementing the full lifecycle contract:
/// start/attach(cursor replay)/cancel/inspect/resume_gate, event
/// order, deadline timeout, failure + retry request, child tasks,
/// usage events.
#[derive(Clone, Default)]
pub struct FakeTaskExecutor {
    inner: Arc<Mutex<Inner>>,
}

impl FakeTaskExecutor {
    pub fn new() -> Self {
        Self::default()
    }
    /// Script behavior for one task id (default: plain completion).
    pub fn script(&self, task_id: &str, behavior: FakeBehavior) {
        self.inner
            .lock()
            .unwrap()
            .behaviors
            .insert(task_id.to_string(), behavior);
    }

    fn push(task: &mut FakeTask, task_id: &str, kind: ExecutorEventKind, payload: Value) {
        let sequence = task.events.len() as u64 + 1;
        task.events.push(ExecutorEvent {
            cursor: ExecutorCursor { sequence },
            task_id: task_id.to_string(),
            kind,
            payload,
        });
    }

    /// Drive a task from start/resume to its next park/terminal
    /// state, appending events in contract order.
    fn drive(task: &mut FakeTask, task_id: &str, resumed: bool) {
        let b = task.behavior.clone();
        if !resumed {
            Self::push(task, task_id, ExecutorEventKind::Started, json!({}));
            Self::push(
                task,
                task_id,
                ExecutorEventKind::Progress,
                json!({"note": "working"}),
            );
            if b.tool_call {
                Self::push(
                    task,
                    task_id,
                    ExecutorEventKind::ToolCall,
                    json!({"tool_call_id": format!("{task_id}-tool-1"),
                           "tool_name": "read_file"}),
                );
                Self::push(
                    task,
                    task_id,
                    ExecutorEventKind::ToolResult,
                    json!({"tool_call_id": format!("{task_id}-tool-1"),
                           "state": "completed"}),
                );
            }
            if b.spawn_child {
                let child = format!("{task_id}-child-1");
                task.child_task_ids.push(child.clone());
                Self::push(
                    task,
                    task_id,
                    ExecutorEventKind::ChildStarted,
                    json!({"child_task_id": child, "depth": 1}),
                );
            }
            if b.wait_gate {
                task.gate_id = Some("gate-1".into());
                task.state = TaskState::WaitingGate;
                Self::push(
                    task,
                    task_id,
                    ExecutorEventKind::GateRequested,
                    json!({"gate_id": "gate-1", "capability": "shell.exec"}),
                );
                return;
            }
        }
        if b.hang {
            task.state = TaskState::Running;
            return;
        }
        if let Some(message) = &b.fail_with {
            if b.fail_retryable {
                Self::push(
                    task,
                    task_id,
                    ExecutorEventKind::RetryRequested,
                    json!({"reason": message, "effect": "none"}),
                );
            }
            if b.spawn_child {
                Self::push(
                    task,
                    task_id,
                    ExecutorEventKind::ChildFailed,
                    json!({"child_task_id": format!("{task_id}-child-1")}),
                );
            }
            task.state = TaskState::Failed;
            Self::push(
                task,
                task_id,
                ExecutorEventKind::Failed,
                json!({"message": message, "retryable": b.fail_retryable}),
            );
            return;
        }
        if b.emit_usage {
            Self::push(
                task,
                task_id,
                ExecutorEventKind::Usage,
                json!({
                    "usage_id": format!("{task_id}-usage-1"),
                    "request_order": 1,
                    "input_tokens": 120, "output_tokens": 40,
                    "cached_tokens": null,
                    "accounting_source": "provider_reported",
                    "completeness": "partial",
                }),
            );
        }
        if b.spawn_child {
            Self::push(
                task,
                task_id,
                ExecutorEventKind::ChildCompleted,
                json!({"child_task_id": format!("{task_id}-child-1")}),
            );
        }
        task.state = TaskState::Completed;
        Self::push(
            task,
            task_id,
            ExecutorEventKind::Completed,
            json!({"result": "done"}),
        );
    }

    fn unknown(task_id: &str) -> ExecutorError {
        ExecutorError::new(
            ExecutorErrorCode::UnknownTask,
            format!("unknown task {task_id}"),
        )
    }
}

impl TaskExecutor for FakeTaskExecutor {
    fn executor_key(&self) -> &str {
        "fake"
    }

    fn start<'a>(&'a self, request: TaskRequest) -> BoxFuture<'a, ExecutorResult<TaskHandle>> {
        Box::pin(async move {
            if request.schema_version != EXECUTION_SCHEMA_VERSION {
                return Err(ExecutorError::new(
                    ExecutorErrorCode::InvalidRequest,
                    format!("unsupported schema_version {}", request.schema_version),
                ));
            }
            if request.depth > 8 {
                return Err(ExecutorError::new(
                    ExecutorErrorCode::CapabilityDenied,
                    "task depth exceeds bound 8",
                ));
            }
            let task_id = request.task_id.clone();
            {
                let mut inner = self.inner.lock().unwrap();
                if inner.tasks.contains_key(&task_id) {
                    // Idempotent start: same task id returns the
                    // existing handle, never a second execution.
                    return Ok(TaskHandle {
                        task_id,
                        executor_key: "fake".into(),
                        checkpoint_ref: Some("fake:v1".into()),
                        provider_session_id: None,
                    });
                }
                let behavior = inner.behaviors.get(&task_id).cloned().unwrap_or_default();
                let mut task = FakeTask {
                    state: TaskState::Running,
                    events: vec![],
                    child_task_ids: vec![],
                    gate_id: None,
                    behavior,
                };
                Self::drive(&mut task, &task_id, false);
                inner.tasks.insert(task_id.clone(), task);
            }
            if let Some(deadline_ms) = request.deadline_ms {
                let inner = self.inner.clone();
                let id = task_id.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(deadline_ms)).await;
                    let mut inner = inner.lock().unwrap();
                    if let Some(task) = inner.tasks.get_mut(&id) {
                        if !task.state.is_terminal() && task.state != TaskState::WaitingGate {
                            task.state = TaskState::TimedOut;
                            Self::push(
                                task,
                                &id,
                                ExecutorEventKind::TimedOut,
                                json!({"deadline_ms": deadline_ms}),
                            );
                        }
                    }
                });
            }
            Ok(TaskHandle {
                task_id,
                executor_key: "fake".into(),
                checkpoint_ref: Some("fake:v1".into()),
                provider_session_id: None,
            })
        })
    }

    fn attach<'a>(
        &'a self,
        handle: TaskHandle,
        after: Option<ExecutorCursor>,
    ) -> BoxFuture<'a, ExecutorResult<TaskStream>> {
        Box::pin(async move {
            let events = {
                let inner = self.inner.lock().unwrap();
                let task = inner
                    .tasks
                    .get(&handle.task_id)
                    .ok_or_else(|| Self::unknown(&handle.task_id))?;
                let after_seq = after.map(|c| c.sequence).unwrap_or(0);
                task.events
                    .iter()
                    .filter(|e| e.cursor.sequence > after_seq)
                    .cloned()
                    .collect::<Vec<_>>()
            };
            let (tx, rx) = tokio::sync::mpsc::channel(64);
            tokio::spawn(async move {
                for ev in events {
                    if tx.send(ev).await.is_err() {
                        break;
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
        Box::pin(async move {
            let mut inner = self.inner.lock().unwrap();
            let task = inner
                .tasks
                .get_mut(&handle.task_id)
                .ok_or_else(|| Self::unknown(&handle.task_id))?;
            if task.state.is_terminal() {
                return Ok(()); // idempotent
            }
            if !task.child_task_ids.is_empty() {
                let children = task.child_task_ids.clone();
                for child in children {
                    Self::push(
                        task,
                        &handle.task_id,
                        ExecutorEventKind::ChildCancelled,
                        json!({"child_task_id": child}),
                    );
                }
            }
            task.state = TaskState::Cancelled;
            task.gate_id = None;
            Self::push(
                task,
                &handle.task_id,
                ExecutorEventKind::Cancelled,
                json!({"reason": format!("{reason:?}")}),
            );
            Ok(())
        })
    }

    fn inspect<'a>(&'a self, handle: TaskHandle) -> BoxFuture<'a, ExecutorResult<TaskStatus>> {
        Box::pin(async move {
            let inner = self.inner.lock().unwrap();
            let task = inner
                .tasks
                .get(&handle.task_id)
                .ok_or_else(|| Self::unknown(&handle.task_id))?;
            Ok(TaskStatus {
                task_id: handle.task_id,
                state: task.state,
                cursor: ExecutorCursor {
                    sequence: task.events.len() as u64,
                },
                detail: None,
                child_task_ids: task.child_task_ids.clone(),
            })
        })
    }

    fn resume_gate<'a>(
        &'a self,
        handle: TaskHandle,
        decision: GateDecision,
    ) -> BoxFuture<'a, ExecutorResult<()>> {
        Box::pin(async move {
            if decision.decided_by.trim().is_empty() {
                return Err(ExecutorError::new(
                    ExecutorErrorCode::CapabilityDenied,
                    "gate decision must name the deciding actor; \
                     an executor cannot approve its own request",
                ));
            }
            let mut inner = self.inner.lock().unwrap();
            let task = inner
                .tasks
                .get_mut(&handle.task_id)
                .ok_or_else(|| Self::unknown(&handle.task_id))?;
            if task.state != TaskState::WaitingGate
                || task.gate_id.as_deref() != Some(decision.gate_id.as_str())
            {
                return Err(ExecutorError::new(
                    ExecutorErrorCode::UnknownGate,
                    format!("task is not waiting on gate {}", decision.gate_id),
                ));
            }
            task.gate_id = None;
            Self::push(
                task,
                &handle.task_id,
                ExecutorEventKind::GateResumed,
                json!({"gate_id": decision.gate_id,
                       "outcome": format!("{:?}", decision.outcome),
                       "decided_by": decision.decided_by}),
            );
            match decision.outcome {
                GateOutcome::Denied => {
                    task.state = TaskState::Failed;
                    Self::push(
                        task,
                        &handle.task_id,
                        ExecutorEventKind::Failed,
                        json!({"message": "gate denied", "retryable": false}),
                    );
                }
                GateOutcome::Approved | GateOutcome::Answered => {
                    task.state = TaskState::Running;
                    Self::drive(task, &handle.task_id, true);
                }
            }
            Ok(())
        })
    }
}

/// Fake [`ToolExecutor`]: one read-only and one mutating tool;
/// mutating work without the `mutating` capability is denied.
#[derive(Default)]
pub struct FakeToolExecutor;

impl ToolExecutor for FakeToolExecutor {
    fn tools(&self) -> Vec<ToolSpec> {
        vec![
            ToolSpec {
                name: "read_file".into(),
                effect_class: EffectClass::LocalIdempotent,
                input_schema: json!({"type": "object"}),
                supports_cancel: true,
            },
            ToolSpec {
                name: "write_file".into(),
                effect_class: EffectClass::ExternalNonIdempotent,
                input_schema: json!({"type": "object"}),
                supports_cancel: true,
            },
        ]
    }

    fn execute<'a>(&'a self, request: ToolRequest) -> BoxFuture<'a, ExecutorResult<ToolResult>> {
        Box::pin(async move {
            let spec = self
                .tools()
                .into_iter()
                .find(|t| t.name == request.tool_name);
            let Some(spec) = spec else {
                return Ok(ToolResult {
                    tool_call_id: request.tool_call_id,
                    state: ToolCallState::Failed,
                    output: Value::Null,
                    error: Some(format!("unknown tool {}", request.tool_name)),
                });
            };
            if spec.effect_class == EffectClass::ExternalNonIdempotent
                && !request.capabilities.iter().any(|c| c == "mutating")
            {
                return Ok(ToolResult {
                    tool_call_id: request.tool_call_id,
                    state: ToolCallState::Denied,
                    output: Value::Null,
                    error: Some("mutating capability not granted".into()),
                });
            }
            Ok(ToolResult {
                tool_call_id: request.tool_call_id,
                state: ToolCallState::Completed,
                output: json!({"tool": request.tool_name, "echo": request.arguments}),
                error: None,
            })
        })
    }
}

/// Fake pure [`DeterministicHandler`] (`builtin.fake_map`): echoes
/// input with a marker; fails retryably on `{"fail": true}`.
#[derive(Default)]
pub struct FakeDeterministicHandler;

impl DeterministicHandler for FakeDeterministicHandler {
    fn spec(&self) -> HandlerSpec {
        HandlerSpec {
            handler_key: "builtin.fake_map".into(),
            schema_version: 1,
            input_schema: json!({"type": "object"}),
            output_schema: json!({"type": "object"}),
            effect_class: EffectClass::Pure,
            supports_cancel: true,
            retryable_error_classes: vec!["transient".into()],
        }
    }

    fn execute<'a>(
        &'a self,
        input: Value,
        _context: HandlerContext,
    ) -> BoxFuture<'a, Result<Value, HandlerFailure>> {
        Box::pin(async move {
            if input["fail"] == json!(true) {
                return Err(HandlerFailure {
                    error_class: "transient".into(),
                    message: "scripted failure".into(),
                    retryable: true,
                });
            }
            Ok(json!({"mapped": input}))
        })
    }
}

/// Fake [`ResourceMonitor`] that honestly reports unknown: every
/// sensor `None`, validity `Unknown` — never fabricated zeros.
#[derive(Default)]
pub struct FakeResourceMonitor;

impl ResourceMonitor for FakeResourceMonitor {
    fn sample<'a>(&'a self, scope: ResourceScope) -> BoxFuture<'a, ExecutorResult<ResourceSample>> {
        Box::pin(async move {
            Ok(ResourceSample::unknown(
                scope,
                "1970-01-01T00:00:00Z",
                "fake",
            ))
        })
    }
}

/// In-memory [`UsageRecorder`] with idempotent dedup on `usage_id`.
#[derive(Clone, Default)]
pub struct InMemoryUsageRecorder {
    records: Arc<Mutex<HashMap<String, UsageRecord>>>,
}

impl InMemoryUsageRecorder {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn records(&self) -> Vec<UsageRecord> {
        let mut out: Vec<UsageRecord> = self.records.lock().unwrap().values().cloned().collect();
        out.sort_by_key(|r| r.request_order);
        out
    }
}

impl UsageRecorder for InMemoryUsageRecorder {
    fn record<'a>(&'a self, record: UsageRecord) -> BoxFuture<'a, ExecutorResult<RecordOutcome>> {
        Box::pin(async move {
            let mut records = self.records.lock().unwrap();
            if records.contains_key(&record.usage_id) {
                return Ok(RecordOutcome::Duplicate);
            }
            records.insert(record.usage_id.clone(), record);
            Ok(RecordOutcome::Recorded)
        })
    }
}
