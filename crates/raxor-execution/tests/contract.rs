//! R0 adapter contract tests (WORKFLOW-ADR §10.2 Wave R0): the
//! fake executor passes the lifecycle contract every future adapter
//! (ACP, RIGA, local model) must pass — start, attach/cursor
//! replay, event order, timeout, cancellation (+ child
//! propagation), failure + retry request, child tasks, tool
//! result, usage, gate resume. Public API only.
use raxor_execution::fake::*;
use raxor_execution::*;
use serde_json::json;

fn request(task_id: &str) -> TaskRequest {
    let mut r = TaskRequest::new(task_id, "conv-1");
    r.instruction = "do the thing".into();
    r
}

fn kinds(events: &[ExecutorEvent]) -> Vec<ExecutorEventKind> {
    events.iter().map(|e| e.kind).collect()
}

#[tokio::test]
async fn lifecycle_event_order_and_cursor_replay() {
    let exec = FakeTaskExecutor::new();
    exec.script(
        "t1",
        FakeBehavior {
            tool_call: true,
            spawn_child: true,
            emit_usage: true,
            ..Default::default()
        },
    );
    let handle = exec.start(request("t1")).await.unwrap();
    assert_eq!(handle.task_id, "t1");
    assert_eq!(handle.executor_key, "fake");
    // Idempotent start: same id, no second execution.
    let again = exec.start(request("t1")).await.unwrap();
    assert_eq!(again, handle);

    let events = exec
        .attach(handle.clone(), None)
        .await
        .unwrap()
        .collect()
        .await;
    assert_eq!(
        kinds(&events),
        [
            ExecutorEventKind::Started,
            ExecutorEventKind::Progress,
            ExecutorEventKind::ToolCall,
            ExecutorEventKind::ToolResult,
            ExecutorEventKind::ChildStarted,
            ExecutorEventKind::Usage,
            ExecutorEventKind::ChildCompleted,
            ExecutorEventKind::Completed,
        ]
    );
    // Cursors are strictly monotonic from 1.
    for (i, ev) in events.iter().enumerate() {
        assert_eq!(ev.cursor.sequence, i as u64 + 1);
        assert_eq!(ev.task_id, "t1");
    }
    // Attach after a cursor replays only later events.
    let tail = exec
        .attach(handle.clone(), Some(ExecutorCursor { sequence: 5 }))
        .await
        .unwrap()
        .collect()
        .await;
    assert_eq!(kinds(&tail)[0], ExecutorEventKind::Usage);
    assert_eq!(tail.len(), 3);

    let status = exec.inspect(handle).await.unwrap();
    assert_eq!(status.state, TaskState::Completed);
    assert_eq!(status.child_task_ids, ["t1-child-1"]);
    assert_eq!(status.cursor.sequence, events.len() as u64);
}

#[tokio::test]
async fn gate_park_resume_approve_and_deny() {
    let exec = FakeTaskExecutor::new();
    exec.script(
        "t-gate",
        FakeBehavior {
            wait_gate: true,
            emit_usage: true,
            ..Default::default()
        },
    );
    let handle = exec.start(request("t-gate")).await.unwrap();
    let status = exec.inspect(handle.clone()).await.unwrap();
    assert_eq!(status.state, TaskState::WaitingGate);
    let parked = exec
        .attach(handle.clone(), None)
        .await
        .unwrap()
        .collect()
        .await;
    assert_eq!(
        kinds(&parked).last().unwrap(),
        &ExecutorEventKind::GateRequested
    );

    // Executor cannot approve its own request: no decider, no resume.
    let err = exec
        .resume_gate(
            handle.clone(),
            GateDecision {
                gate_id: "gate-1".into(),
                outcome: GateOutcome::Approved,
                decided_by: "".into(),
                payload: json!(null),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ExecutorErrorCode::CapabilityDenied);
    // Wrong gate id is a typed error, state unchanged.
    let err = exec
        .resume_gate(
            handle.clone(),
            GateDecision {
                gate_id: "gate-nope".into(),
                outcome: GateOutcome::Approved,
                decided_by: "user:li".into(),
                payload: json!(null),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ExecutorErrorCode::UnknownGate);

    exec.resume_gate(
        handle.clone(),
        GateDecision {
            gate_id: "gate-1".into(),
            outcome: GateOutcome::Approved,
            decided_by: "user:li".into(),
            payload: json!(null),
        },
    )
    .await
    .unwrap();
    let events = exec
        .attach(
            handle.clone(),
            Some(ExecutorCursor {
                sequence: parked.len() as u64,
            }),
        )
        .await
        .unwrap()
        .collect()
        .await;
    assert_eq!(
        kinds(&events),
        [
            ExecutorEventKind::GateResumed,
            ExecutorEventKind::Usage,
            ExecutorEventKind::Completed,
        ]
    );
    assert_eq!(
        exec.inspect(handle).await.unwrap().state,
        TaskState::Completed
    );

    // Denial fails the same attempt; no silent continuation.
    exec.script(
        "t-deny",
        FakeBehavior {
            wait_gate: true,
            ..Default::default()
        },
    );
    let handle = exec.start(request("t-deny")).await.unwrap();
    exec.resume_gate(
        handle.clone(),
        GateDecision {
            gate_id: "gate-1".into(),
            outcome: GateOutcome::Denied,
            decided_by: "user:li".into(),
            payload: json!(null),
        },
    )
    .await
    .unwrap();
    let events = exec
        .attach(handle.clone(), None)
        .await
        .unwrap()
        .collect()
        .await;
    assert_eq!(kinds(&events).last().unwrap(), &ExecutorEventKind::Failed);
    assert_eq!(exec.inspect(handle).await.unwrap().state, TaskState::Failed);
}

#[tokio::test]
async fn cancel_propagates_to_children_and_is_idempotent() {
    let exec = FakeTaskExecutor::new();
    exec.script(
        "t-hang",
        FakeBehavior {
            hang: true,
            spawn_child: true,
            ..Default::default()
        },
    );
    let handle = exec.start(request("t-hang")).await.unwrap();
    assert_eq!(
        exec.inspect(handle.clone()).await.unwrap().state,
        TaskState::Running
    );
    exec.cancel(handle.clone(), CancelReason::UserRequested)
        .await
        .unwrap();
    exec.cancel(handle.clone(), CancelReason::UserRequested)
        .await
        .unwrap();
    let events = exec
        .attach(handle.clone(), None)
        .await
        .unwrap()
        .collect()
        .await;
    assert_eq!(
        kinds(&events),
        [
            ExecutorEventKind::Started,
            ExecutorEventKind::Progress,
            ExecutorEventKind::ChildStarted,
            ExecutorEventKind::ChildCancelled,
            ExecutorEventKind::Cancelled,
        ]
    );
    assert_eq!(
        exec.inspect(handle).await.unwrap().state,
        TaskState::Cancelled
    );
}

#[tokio::test]
async fn deadline_times_out_hanging_task() {
    let exec = FakeTaskExecutor::new();
    exec.script(
        "t-slow",
        FakeBehavior {
            hang: true,
            ..Default::default()
        },
    );
    let mut req = request("t-slow");
    req.deadline_ms = Some(30);
    let handle = exec.start(req).await.unwrap();
    for _ in 0..100 {
        if exec.inspect(handle.clone()).await.unwrap().state == TaskState::TimedOut {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(
        exec.inspect(handle.clone()).await.unwrap().state,
        TaskState::TimedOut
    );
    let events = exec.attach(handle, None).await.unwrap().collect().await;
    assert_eq!(kinds(&events).last().unwrap(), &ExecutorEventKind::TimedOut);
}

#[tokio::test]
async fn failure_retry_request_and_unknown_handles() {
    let exec = FakeTaskExecutor::new();
    exec.script(
        "t-fail",
        FakeBehavior {
            fail_with: Some("provider unavailable".into()),
            fail_retryable: true,
            ..Default::default()
        },
    );
    let handle = exec.start(request("t-fail")).await.unwrap();
    let events = exec
        .attach(handle.clone(), None)
        .await
        .unwrap()
        .collect()
        .await;
    assert_eq!(
        kinds(&events),
        [
            ExecutorEventKind::Started,
            ExecutorEventKind::Progress,
            ExecutorEventKind::RetryRequested,
            ExecutorEventKind::Failed,
        ]
    );
    assert_eq!(events.last().unwrap().payload["retryable"], json!(true));
    assert_eq!(exec.inspect(handle).await.unwrap().state, TaskState::Failed);

    let ghost = TaskHandle {
        task_id: "ghost".into(),
        executor_key: "fake".into(),
        checkpoint_ref: None,
        provider_session_id: None,
    };
    assert_eq!(
        exec.inspect(ghost.clone()).await.unwrap_err().code,
        ExecutorErrorCode::UnknownTask
    );
    assert_eq!(
        exec.attach(ghost.clone(), None).await.unwrap_err().code,
        ExecutorErrorCode::UnknownTask
    );
    assert_eq!(
        exec.cancel(ghost, CancelReason::Shutdown)
            .await
            .unwrap_err()
            .code,
        ExecutorErrorCode::UnknownTask
    );

    // Depth bound is enforced at start.
    let mut deep = request("t-deep");
    deep.depth = 99;
    assert_eq!(
        exec.start(deep).await.unwrap_err().code,
        ExecutorErrorCode::CapabilityDenied
    );
}

#[tokio::test]
async fn tool_executor_capability_boundary() {
    let tools = FakeToolExecutor;
    let specs = tools.tools();
    assert_eq!(specs.len(), 2);
    let read = tools
        .execute(ToolRequest {
            tool_call_id: "c1".into(),
            task_id: "t1".into(),
            tool_name: "read_file".into(),
            arguments: json!({"path": "src/lib.rs"}),
            idempotency_key: None,
            timeout_ms: None,
            capabilities: vec![],
        })
        .await
        .unwrap();
    assert_eq!(read.state, ToolCallState::Completed);
    // Mutating tool without the capability grant is denied, not run.
    let denied = tools
        .execute(ToolRequest {
            tool_call_id: "c2".into(),
            task_id: "t1".into(),
            tool_name: "write_file".into(),
            arguments: json!({"path": "x"}),
            idempotency_key: None,
            timeout_ms: None,
            capabilities: vec![],
        })
        .await
        .unwrap();
    assert_eq!(denied.state, ToolCallState::Denied);
    let allowed = tools
        .execute(ToolRequest {
            tool_call_id: "c3".into(),
            task_id: "t1".into(),
            tool_name: "write_file".into(),
            arguments: json!({"path": "x"}),
            idempotency_key: Some("write:x:1".into()),
            timeout_ms: None,
            capabilities: vec!["mutating".into()],
        })
        .await
        .unwrap();
    assert_eq!(allowed.state, ToolCallState::Completed);
}

#[tokio::test]
async fn deterministic_handler_and_resource_unknown() {
    let handler = FakeDeterministicHandler;
    let spec = handler.spec();
    assert_eq!(spec.effect_class, EffectClass::Pure);
    let out = handler
        .execute(json!({"a": 1}), HandlerContext::default())
        .await
        .unwrap();
    assert_eq!(out, json!({"mapped": {"a": 1}}));
    let failure = handler
        .execute(json!({"fail": true}), HandlerContext::default())
        .await
        .unwrap_err();
    assert!(failure.retryable);
    assert_eq!(failure.error_class, "transient");

    let monitor = FakeResourceMonitor;
    let sample = monitor
        .sample(ResourceScope::Task {
            task_id: "t1".into(),
        })
        .await
        .unwrap();
    assert_eq!(sample.validity, SampleValidity::Unknown);
    // Unknown is None everywhere, never fabricated zero.
    assert_eq!(sample.rss_bytes, None);
    assert_eq!(sample.cpu_percent, None);
    assert_eq!(sample.vram_used_bytes, None);
    let text = serde_json::to_string(&sample).unwrap();
    assert!(!text.contains("rss_bytes"), "{text}");
}

#[tokio::test]
async fn usage_recorder_idempotent_and_unknown_preserved() {
    let recorder = InMemoryUsageRecorder::new();
    let record = UsageRecord {
        usage_id: "u1".into(),
        task_id: "t1".into(),
        workflow_run_id: Some("wr1".into()),
        conversation_id: Some("conv-1".into()),
        request_order: 1,
        provider_id: Some("provider".into()),
        model: Some("model".into()),
        api: Some("responses".into()),
        input_tokens: Some(120),
        output_tokens: None,
        cached_tokens: None,
        accounting_source: AccountingSource::ProviderReported,
        completeness: UsageCompleteness::Partial,
    };
    assert_eq!(
        recorder.record(record.clone()).await.unwrap(),
        RecordOutcome::Recorded
    );
    assert_eq!(
        recorder.record(record).await.unwrap(),
        RecordOutcome::Duplicate
    );
    let records = recorder.records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].output_tokens, None);
    assert_eq!(records[0].completeness, UsageCompleteness::Partial);
}

#[test]
fn boundary_types_serialize_round_trip() {
    let mut req = request("t1");
    req.workflow_run_id = Some("wr1".into());
    req.capabilities = vec!["mutating".into()];
    req.resource_request.memory_estimate_bytes = Some(1 << 30);
    let text = serde_json::to_string(&req).unwrap();
    let back: TaskRequest = serde_json::from_str(&text).unwrap();
    assert_eq!(back, req);

    let handle = TaskHandle {
        task_id: "t1".into(),
        executor_key: "fake".into(),
        checkpoint_ref: Some("fake:v1".into()),
        provider_session_id: None,
    };
    let back: TaskHandle = serde_json::from_str(&serde_json::to_string(&handle).unwrap()).unwrap();
    assert_eq!(back, handle);

    let event = ExecutorEvent {
        cursor: ExecutorCursor { sequence: 7 },
        task_id: "t1".into(),
        kind: ExecutorEventKind::GateRequested,
        payload: json!({"gate_id": "gate-1"}),
    };
    let back: ExecutorEvent =
        serde_json::from_str(&serde_json::to_string(&event).unwrap()).unwrap();
    assert_eq!(back, event);

    let decision = GateDecision {
        gate_id: "gate-1".into(),
        outcome: GateOutcome::Approved,
        decided_by: "user:li".into(),
        payload: json!(null),
    };
    let back: GateDecision =
        serde_json::from_str(&serde_json::to_string(&decision).unwrap()).unwrap();
    assert_eq!(back, decision);
}
