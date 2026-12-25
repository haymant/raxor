//! R2 dispatch contract tests (§15.14): parallel child success,
//! one-child failure under each join policy, max-depth/count
//! rejection, cancellation propagation, bounded concurrency.
//! Children run through a fake `TaskExecutor`; production children
//! run through the server ACP adapter.

use raxor_agent::{
    ChildSpec, DispatchLimits, JoinPolicy, SubagentDispatcher, TaskLimits, TaskState,
};
use raxor_execution::{
    BoxFuture, CancelReason, ExecutorCursor, ExecutorError, ExecutorErrorCode, ExecutorEvent,
    ExecutorEventKind, ExecutorResult, GateDecision, TaskExecutor, TaskHandle, TaskRequest,
    TaskStatus, TaskStream,
};
use serde_json::json;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

struct FakeChild {
    state: raxor_execution::TaskState,
    events: Vec<ExecutorEvent>,
    cancelled: Arc<AtomicBool>,
}

/// Fake executor: instruction containing "fail" fails, "slow"
/// waits until cancelled (or 5s), otherwise completes after a
/// short delay. Tracks peak concurrency.
struct FakeExecutor {
    tasks: Mutex<HashMap<String, Arc<Mutex<FakeChild>>>>,
    running: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
}

impl FakeExecutor {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            tasks: Mutex::new(HashMap::new()),
            running: Arc::new(AtomicUsize::new(0)),
            peak: Arc::new(AtomicUsize::new(0)),
        })
    }
    fn emit(
        child: &Arc<Mutex<FakeChild>>,
        task_id: &str,
        kind: ExecutorEventKind,
        payload: serde_json::Value,
    ) {
        let mut child = child.lock().unwrap();
        let sequence = child.events.len() as u64 + 1;
        child.events.push(ExecutorEvent {
            cursor: ExecutorCursor { sequence },
            task_id: task_id.into(),
            kind,
            payload,
        });
    }
}

impl TaskExecutor for FakeExecutor {
    fn executor_key(&self) -> &str {
        "fake"
    }
    fn start<'a>(&'a self, request: TaskRequest) -> BoxFuture<'a, ExecutorResult<TaskHandle>> {
        Box::pin(async move {
            let child = Arc::new(Mutex::new(FakeChild {
                state: raxor_execution::TaskState::Running,
                events: Vec::new(),
                cancelled: Arc::new(AtomicBool::new(false)),
            }));
            self.tasks
                .lock()
                .unwrap()
                .insert(request.task_id.clone(), child.clone());
            Self::emit(
                &child,
                &request.task_id,
                ExecutorEventKind::Started,
                json!({}),
            );
            let cancelled = child.lock().unwrap().cancelled.clone();
            let running = self.running.clone();
            let peak = self.peak.clone();
            let task_id = request.task_id.clone();
            let instruction = request.instruction.clone();
            tokio::spawn(async move {
                let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                let finish = |child: &Arc<Mutex<FakeChild>>,
                              state: raxor_execution::TaskState,
                              kind: ExecutorEventKind,
                              payload: serde_json::Value| {
                    child.lock().unwrap().state = state;
                    Self::emit(child, &task_id, kind, payload);
                };
                if instruction.contains("slow") {
                    for _ in 0..500 {
                        if cancelled.load(Ordering::SeqCst) {
                            finish(
                                &child,
                                raxor_execution::TaskState::Cancelled,
                                ExecutorEventKind::Cancelled,
                                json!({"message": "cancel confirmed"}),
                            );
                            running.fetch_sub(1, Ordering::SeqCst);
                            return;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    }
                    finish(
                        &child,
                        raxor_execution::TaskState::Completed,
                        ExecutorEventKind::Completed,
                        json!({"output": {"text": "slow done"}}),
                    );
                } else {
                    tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                    if cancelled.load(Ordering::SeqCst) {
                        finish(
                            &child,
                            raxor_execution::TaskState::Cancelled,
                            ExecutorEventKind::Cancelled,
                            json!({"message": "cancel confirmed"}),
                        );
                    } else if instruction.contains("fail") {
                        finish(
                            &child,
                            raxor_execution::TaskState::Failed,
                            ExecutorEventKind::Failed,
                            json!({"message": "boom", "error_class": "agent_error"}),
                        );
                    } else {
                        finish(
                            &child,
                            raxor_execution::TaskState::Completed,
                            ExecutorEventKind::Completed,
                            json!({"output": {"text": format!("done: {instruction}")}}),
                        );
                    }
                }
                running.fetch_sub(1, Ordering::SeqCst);
            });
            Ok(TaskHandle {
                task_id: request.task_id,
                executor_key: "fake".into(),
                checkpoint_ref: None,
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
            let child = self
                .tasks
                .lock()
                .unwrap()
                .get(&handle.task_id)
                .cloned()
                .ok_or_else(|| ExecutorError::new(ExecutorErrorCode::UnknownTask, "unknown"))?;
            let (tx, rx) = mpsc::channel(64);
            tokio::spawn(async move {
                let mut sent = after.map(|c| c.sequence).unwrap_or(0);
                loop {
                    let (events, state) = {
                        let child = child.lock().unwrap();
                        (
                            child
                                .events
                                .iter()
                                .filter(|e| e.cursor.sequence > sent)
                                .cloned()
                                .collect::<Vec<_>>(),
                            child.state,
                        )
                    };
                    let mut terminal = false;
                    for event in events {
                        sent = event.cursor.sequence;
                        terminal = event.kind.is_terminal();
                        if tx.send(event).await.is_err() {
                            return;
                        }
                    }
                    if terminal || state.is_terminal() {
                        return;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            });
            Ok(TaskStream::from_receiver(rx))
        })
    }
    fn cancel<'a>(
        &'a self,
        handle: TaskHandle,
        _reason: CancelReason,
    ) -> BoxFuture<'a, ExecutorResult<()>> {
        Box::pin(async move {
            if let Some(child) = self.tasks.lock().unwrap().get(&handle.task_id) {
                child
                    .lock()
                    .unwrap()
                    .cancelled
                    .store(true, Ordering::SeqCst);
            }
            Ok(())
        })
    }
    fn inspect<'a>(&'a self, handle: TaskHandle) -> BoxFuture<'a, ExecutorResult<TaskStatus>> {
        Box::pin(async move {
            let child = self
                .tasks
                .lock()
                .unwrap()
                .get(&handle.task_id)
                .cloned()
                .ok_or_else(|| ExecutorError::new(ExecutorErrorCode::UnknownTask, "unknown"))?;
            let child = child.lock().unwrap();
            Ok(TaskStatus {
                task_id: handle.task_id,
                state: child.state,
                cursor: ExecutorCursor {
                    sequence: child.events.len() as u64,
                },
                detail: None,
                child_task_ids: Vec::new(),
            })
        })
    }
    fn resume_gate<'a>(
        &'a self,
        _handle: TaskHandle,
        _decision: GateDecision,
    ) -> BoxFuture<'a, ExecutorResult<()>> {
        Box::pin(async {
            Err(ExecutorError::new(
                ExecutorErrorCode::UnknownGate,
                "no gates in fake",
            ))
        })
    }
}

fn child(id: &str, profile: &str, instruction: &str) -> ChildSpec {
    ChildSpec {
        task_id: id.into(),
        profile: profile.into(),
        instruction: instruction.into(),
        workspace_id: Some("ws-1".into()),
        worktree_id: None,
        tool_allowlist: None,
        timeout_ms: None,
        request: TaskRequest::new(id, "conv-1"),
    }
}

fn dispatcher(
    exec: Arc<FakeExecutor>,
    limits: DispatchLimits,
) -> Arc<SubagentDispatcher<FakeExecutor>> {
    Arc::new(SubagentDispatcher::new(exec, limits))
}

#[tokio::test]
async fn parallel_children_succeed_with_bounded_concurrency() {
    let exec = FakeExecutor::new();
    let dispatcher = dispatcher(
        exec.clone(),
        DispatchLimits {
            task: TaskLimits {
                max_depth: 2,
                max_children_per_parent: 8,
                max_total_tasks: 64,
            },
            max_concurrent: 2,
        },
    );
    let children: Vec<ChildSpec> = (0..6)
        .map(|i| child(&format!("c{i}"), "explore", "look around"))
        .collect();
    let (outcome, records) = dispatcher
        .dispatch("parent", 0, children, JoinPolicy::AllOrNothing)
        .await
        .unwrap();
    assert!(outcome.ok);
    assert_eq!(outcome.succeeded, 6);
    assert!(
        exec.peak.load(Ordering::SeqCst) <= 2,
        "peak {}",
        exec.peak.load(Ordering::SeqCst)
    );
    assert!(
        exec.peak.load(Ordering::SeqCst) >= 2,
        "siblings actually parallel"
    );
    // Records: parent + 6 children, depth 1, read-only allowlist
    // without write/task.
    assert_eq!(records.len(), 7);
    let c0 = records.iter().find(|r| r.id == "c0").unwrap();
    assert_eq!(c0.depth, 1);
    assert_eq!(c0.state, TaskState::Completed);
    assert!(!c0
        .tool_allowlist
        .iter()
        .any(|t| t == "write" || t == "task"));
}

#[tokio::test]
async fn one_child_failure_under_each_join_policy() {
    // AllOrNothing: failure cancels slow sibling, join fails,
    // failure preserved.
    let exec = FakeExecutor::new();
    let d = dispatcher(exec, DispatchLimits::default());
    let (outcome, _) = d
        .dispatch(
            "p",
            0,
            vec![
                child("a-fail", "build", "fail now"),
                child("b-slow", "build", "slow work"),
            ],
            JoinPolicy::AllOrNothing,
        )
        .await
        .unwrap();
    assert!(!outcome.ok);
    assert_eq!(outcome.failed, 1);
    assert_eq!(outcome.cancelled, 1);
    let failed = outcome
        .children
        .iter()
        .find(|c| c.task_id == "a-fail")
        .unwrap();
    assert!(failed.error.as_deref().unwrap().contains("boom"));

    // CollectAll: every child settles, join ok, failure preserved.
    let exec = FakeExecutor::new();
    let d = dispatcher(exec, DispatchLimits::default());
    let (outcome, _) = d
        .dispatch(
            "p",
            0,
            vec![
                child("a-fail", "build", "fail now"),
                child("b-ok", "explore", "look"),
            ],
            JoinPolicy::CollectAll,
        )
        .await
        .unwrap();
    assert!(outcome.ok);
    assert_eq!((outcome.succeeded, outcome.failed), (1, 1));

    // FirstSuccess: success cancels slow sibling, join ok.
    let exec = FakeExecutor::new();
    let d = dispatcher(exec, DispatchLimits::default());
    let (outcome, _) = d
        .dispatch(
            "p",
            0,
            vec![
                child("a-ok", "explore", "look"),
                child("b-slow", "build", "slow work"),
            ],
            JoinPolicy::FirstSuccess,
        )
        .await
        .unwrap();
    assert!(outcome.ok);
    assert_eq!((outcome.succeeded, outcome.cancelled), (1, 1));

    // FirstSuccess with all failing: join fails.
    let exec = FakeExecutor::new();
    let d = dispatcher(exec, DispatchLimits::default());
    let (outcome, _) = d
        .dispatch(
            "p",
            0,
            vec![
                child("a-fail", "build", "fail"),
                child("b-fail", "build", "fail"),
            ],
            JoinPolicy::FirstSuccess,
        )
        .await
        .unwrap();
    assert!(!outcome.ok);
    assert_eq!(outcome.failed, 2);
}

#[tokio::test]
async fn max_depth_and_child_count_rejected_before_start() {
    let exec = FakeExecutor::new();
    let d = dispatcher(exec.clone(), DispatchLimits::default());
    // Parent already at max depth 2.
    let err = d
        .dispatch(
            "p",
            2,
            vec![child("c", "explore", "look")],
            JoinPolicy::CollectAll,
        )
        .await
        .unwrap_err();
    assert!(err.contains("nest beyond"), "{err}");
    // Fan-out above MAX_TASK_FANOUT=4.
    let children: Vec<ChildSpec> = (0..5)
        .map(|i| child(&format!("c{i}"), "explore", "look"))
        .collect();
    let err = d
        .dispatch("p", 0, children, JoinPolicy::CollectAll)
        .await
        .unwrap_err();
    assert!(err.contains("at most 4"), "{err}");
    // Unknown profile rejected; nothing started.
    let err = d
        .dispatch(
            "p",
            0,
            vec![child("c", "nope", "look")],
            JoinPolicy::CollectAll,
        )
        .await
        .unwrap_err();
    assert!(err.contains("unknown subagent profile"), "{err}");
    assert!(exec.tasks.lock().unwrap().is_empty());
}

#[tokio::test]
async fn cancellation_propagates_to_all_active_children() {
    let exec = FakeExecutor::new();
    let d = dispatcher(exec, DispatchLimits::default());
    let (cancel, handle) = d.dispatch_cancellable(
        "p".into(),
        0,
        vec![
            child("a-slow", "build", "slow a"),
            child("b-slow", "build", "slow b"),
            child("c-slow", "explore", "slow c"),
        ],
        JoinPolicy::CollectAll,
    );
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    cancel.cancel();
    let (outcome, records) = handle.await.unwrap().unwrap();
    assert_eq!(outcome.cancelled, 3);
    assert_eq!(outcome.succeeded, 0);
    assert!(records
        .iter()
        .filter(|r| r.id != "p")
        .all(|r| r.state == TaskState::Cancelled));
}
