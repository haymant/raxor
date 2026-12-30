//! Wave R2 acceptance (§15.14-15): subagent dispatch join policies,
//! read-only denial, approval-gated mutation, anchors. Fake ACP only.
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use raxor_server::{build_state, config::Config, router, AppState};
use serde_json::{json, Value};
use tower::ServiceExt;

fn fake_bin() -> String {
    if let Ok(p) = std::env::var("RAXOR_FAKE_AGENT_BIN") {
        return p;
    }
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/debug/raxor-fake-agent")
        .to_string_lossy()
        .to_string()
}

async fn setup() -> (axum::Router, String, AppState) {
    let dir = std::env::temp_dir().join(format!("raxor-wfp-{}", raxor_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = Config {
        database_url: format!("sqlite://{}/raxor.db", dir.display()),
        lake_dir: dir.join("lake"),
        admin_api_key: None,
        bootstrap_keys_env: None,
        public_origin: None,
        bind: "127.0.0.1:0".into(),
        fake_agent_bin: fake_bin(),
        acp_tunnel_token: None,
        remote_acp_url: None,
        max_artifact_bytes: 1024 * 1024,
        workflows_enabled: true,
        resource_sample_interval_ms: 2000,
        admission_memory_bytes: None,
        admission_vram_bytes: None,
        admission_allow_unknown: false,
        local_model_margin_bytes: 1536 * 1024 * 1024,
        sandbox: Default::default(),
        serverless: false,
    };
    let state = build_state(cfg).await.unwrap();
    let token = std::fs::read_to_string(dir.join("lake/bootstrap-api-key.txt"))
        .unwrap()
        .trim()
        .to_string();
    (router(state.clone()), token, state)
}

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    call_headers(app, method, uri, token, body, &[]).await
}

async fn call_headers(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<Value>,
    headers: &[(&str, &str)],
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"));
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let req = if let Some(b) = body {
        req.header("content-type", "application/json")
            .body(Body::from(b.to_string()))
            .unwrap()
    } else {
        req.body(Body::empty()).unwrap()
    };
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 8 << 20)
        .await
        .unwrap();
    let v: Value =
        serde_json::from_slice(&bytes).unwrap_or(json!({"raw": String::from_utf8_lossy(&bytes)}));
    (status, v)
}

async fn conversation(app: &axum::Router, token: &str) -> String {
    let (s, conv) = call(
        app,
        "POST",
        "/api/v1/conversations",
        token,
        Some(json!({"title": "pilot"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{conv}");
    conv["id"].as_str().unwrap().to_string()
}

async fn publish(app: &axum::Router, token: &str, def: Value) -> Value {
    let (s, tpl) = call(
        app,
        "POST",
        "/api/v1/workflow-templates",
        token,
        Some(json!({"name": "pilot", "definition": def, "publish": true})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{tpl}");
    tpl
}

async fn launch(
    app: &axum::Router,
    token: &str,
    conv: &str,
    tpl: &Value,
    key: &str,
    params: Value,
) -> String {
    let (s, run) = call_headers(
        app,
        "POST",
        "/api/v1/workflow-runs",
        token,
        Some(json!({
            "conversation_id": conv, "template_id": tpl["id"], "params": params
        })),
        &[("idempotency-key", key)],
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{run}");
    run["workflow_run_id"].as_str().unwrap().to_string()
}

async fn snapshot(app: &axum::Router, token: &str, run_id: &str) -> Value {
    let (s, run) = call(
        app,
        "GET",
        &format!("/api/v1/workflow-runs/{run_id}"),
        token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{run}");
    run
}

async fn wait_status(app: &axum::Router, token: &str, run_id: &str, want: &[&str]) -> Value {
    for _ in 0..600 {
        let run = snapshot(app, token, run_id).await;
        if want.contains(&run["status"].as_str().unwrap_or("")) {
            return run;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let run = snapshot(app, token, run_id).await;
    panic!("run {run_id} never reached {want:?}; last: {run}");
}

async fn wait_gate(app: &axum::Router, token: &str, run_id: &str, kind: &str) -> Value {
    for _ in 0..600 {
        let run = snapshot(app, token, run_id).await;
        if let Some(gate) = run["pending_gates"]
            .as_array()
            .and_then(|g| g.iter().find(|g| g["kind"] == kind).cloned())
        {
            assert_eq!(run["status"], json!("waiting_gate"), "{run}");
            return gate;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("no pending {kind} gate for run {run_id}");
}

fn agent_def(args: Value) -> Value {
    json!({
        "schema_version": "raxor.workflow-template.v1",
        "places": [{"key": "start", "is_start": true},
                   {"key": "done", "is_end": true}],
        "transitions": [{"key": "agent", "handler_key": "raxor.agent_task",
                         "args": args}],
        "arcs": [{"from": "start", "to": "agent"},
                 {"from": "agent", "to": "done"}]
    })
}

fn events(state: &AppState, run_id: &str) -> Vec<String> {
    let state = state.clone();
    let run_id = run_id.to_string();
    // Blocking helper for assertions after async waits complete.
    tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(async move {
            raxor_server::db::fetch_all(
                &state.pool,
                "SELECT kind FROM workflow_events WHERE workflow_run_id = ? \
                 ORDER BY sequence",
                &[json!(run_id)],
            )
            .await
            .unwrap()
            .iter()
            .filter_map(|e| e["kind"].as_str().map(|s| s.to_string()))
            .collect()
        })
    })
}

fn dispatch_def(args: Value) -> Value {
    json!({
        "schema_version": "raxor.workflow-template.v1",
        "places": [{"key": "start", "is_start": true},
                   {"key": "done", "is_end": true}],
        "transitions": [{"key": "fanout", "handler_key": "raxor.subagent_dispatch",
                         "args": args}],
        "arcs": [{"from": "start", "to": "fanout"},
                 {"from": "fanout", "to": "done"}]
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn subagent_dispatch_parallel_children_records_and_anchors() {
    // §15.14-15: bounded concurrent children, normalized
    // parent/child task records, anchors cross-linking
    // task/tool/transition.
    let (app, token, state) = setup().await;
    let conv = conversation(&app, &token).await;
    let tpl = publish(
        &app,
        &token,
        dispatch_def(json!({
            "join_policy": "collect_all",
            "max_concurrent": 2,
            "children": [
                {"key": "scout", "subagent_profile": "explore",
                 "instruction": "look around the repo"},
                {"key": "worker", "subagent_profile": "build",
                 "instruction": "implement the thing"}
            ]
        })),
    )
    .await;
    let run_id = launch(&app, &token, &conv, &tpl, "dispatch-1", json!({})).await;
    let done = wait_status(&app, &token, &run_id, &["completed"]).await;
    let tasks = done["tasks"].as_array().unwrap();
    let parent = tasks
        .iter()
        .find(|t| t["kind"] == "subagent_dispatch")
        .expect("parent dispatch task");
    let children: Vec<&Value> = tasks
        .iter()
        .filter(|t| t["parent_task_id"] == parent["id"])
        .collect();
    assert_eq!(children.len(), 2, "{tasks:?}");
    assert!(children
        .iter()
        .all(|t| t["kind"] == "agent_task" && t["status"] == "completed"));
    assert!(children.iter().all(|t| t["executor_key"] == "raxor.acp"));
    // Join outcome preserved on the end token + parent task.
    let end = done["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["place_key"] == "done" && t["state"] == "active")
        .unwrap();
    assert_eq!(end["payload_json"]["join_policy"], json!("collect_all"));
    assert_eq!(end["payload_json"]["succeeded"], json!(2));
    assert_eq!(
        end["payload_json"]["child_task_ids"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let child_profiles: Vec<&str> = end["payload_json"]["children"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["profile"].as_str())
        .collect();
    assert!(child_profiles.contains(&"explore") && child_profiles.contains(&"build"));
    // Anchors: task + transition at minimum, cross-linked.
    let anchors = done["anchors"].as_array().expect("anchors in snapshot");
    assert!(anchors
        .iter()
        .any(|a| a["kind"] == "transition" && a["transition_key"] == "fanout"));
    for child in &children {
        let anchor = anchors
            .iter()
            .find(|a| a["kind"] == "task" && a["id"] == child["id"])
            .expect("child task anchor");
        assert_eq!(anchor["transition_key"], json!("fanout"));
        assert!(anchor["anchor_id"]
            .as_str()
            .unwrap()
            .starts_with("workflow-task-"));
    }
    let kinds = events(&state, &run_id);
    assert!(
        kinds.iter().any(|k| k == "SubagentDispatchStarted"),
        "{kinds:?}"
    );
    assert!(
        kinds.iter().any(|k| k == "SubagentDispatchCompleted"),
        "{kinds:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn join_failure_preserves_children_and_fails_transition() {
    let (app, token, _state) = setup().await;
    let conv = conversation(&app, &token).await;
    let tpl = publish(
        &app,
        &token,
        dispatch_def(json!({
            "join_policy": "all_or_nothing",
            "children": [
                {"key": "bad", "subagent_profile": "build",
                 "instruction": "workflow-fail-first please"},
                {"key": "good", "subagent_profile": "explore",
                 "instruction": "look around"}
            ]
        })),
    )
    .await;
    let run_id = launch(&app, &token, &conv, &tpl, "dispatch-fail", json!({})).await;
    let done = wait_status(&app, &token, &run_id, &["failed"]).await;
    let tasks = done["tasks"].as_array().unwrap();
    let parent = tasks
        .iter()
        .find(|t| t["kind"] == "subagent_dispatch")
        .unwrap();
    // Join record preserved on parent even though transition failed.
    let output = parent["output_json"].clone();
    assert_eq!(output["ok"], json!(false));
    assert_eq!(output["failed"], json!(1));
    let children: Vec<&Value> = tasks
        .iter()
        .filter(|t| t["parent_task_id"] == parent["id"])
        .collect();
    assert_eq!(children.len(), 2);
    assert!(children.iter().any(|t| t["status"] == "failed"));
}

#[tokio::test(flavor = "multi_thread")]
async fn read_only_profile_denies_mutation_by_policy() {
    // §15.14: read-only subagent cannot write; denial is by
    // policy before any user gate, recorded durably.
    let (app, token, state) = setup().await;
    let conv = conversation(&app, &token).await;
    let tpl = publish(
        &app,
        &token,
        agent_def(json!({
            "instruction": "diff permission please",
            "subagent_profile": "explore",
            "on_denial": "continue"
        })),
    )
    .await;
    let run_id = launch(&app, &token, &conv, &tpl, "ro-deny", json!({})).await;
    let done = wait_status(&app, &token, &run_id, &["completed"]).await;
    assert!(done["pending_gates"].as_array().unwrap().is_empty());
    let approvals = done["approvals"].as_array().unwrap();
    assert_eq!(approvals.len(), 1, "{approvals:?}");
    assert_eq!(approvals[0]["status"], json!("denied"));
    assert_eq!(approvals[0]["scope"], json!("policy"));
    assert_eq!(approvals[0]["decided_by"], json!("policy"));
    let kinds = events(&state, &run_id);
    assert!(kinds.iter().any(|k| k == "GateDeniedByPolicy"), "{kinds:?}");
    assert!(!kinds.iter().any(|k| k == "GateRequested"), "{kinds:?}");
    let end = done["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["place_key"] == "done" && t["state"] == "active")
        .unwrap();
    assert_eq!(end["payload_json"]["gate_denied"], json!(true));
    assert_eq!(end["payload_json"]["subagent_profile"], json!("explore"));
    assert_eq!(end["payload_json"]["read_only"], json!(true));
}

#[tokio::test(flavor = "multi_thread")]
async fn mutating_profile_mutation_is_approval_gated() {
    // §15.14: build profile write goes through the server gate;
    // approval resumes the same attempt.
    let (app, token, _state) = setup().await;
    let conv = conversation(&app, &token).await;
    let tpl = publish(
        &app,
        &token,
        agent_def(json!({
            "instruction": "diff permission please",
            "subagent_profile": "build"
        })),
    )
    .await;
    let run_id = launch(&app, &token, &conv, &tpl, "build-gate", json!({})).await;
    let gate = wait_gate(&app, &token, &run_id, "approval").await;
    assert_eq!(gate["capability"], json!("fs.write"));
    let approval_id = gate["id"].as_str().unwrap().to_string();
    let (s, decision) = call(
        &app,
        "POST",
        &format!("/api/v1/approvals/{approval_id}/decision"),
        &token,
        Some(json!({"decision": "allow_once", "decided_by": "operator"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{decision}");
    let done = wait_status(&app, &token, &run_id, &["completed"]).await;
    let end = done["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["place_key"] == "done" && t["state"] == "active")
        .unwrap();
    assert_eq!(end["payload_json"]["subagent_profile"], json!("build"));
    assert_eq!(end["payload_json"]["read_only"], json!(false));
    // Tool-call anchor cross-links to task + transition.
    let anchors = done["anchors"].as_array().unwrap();
    let tool_anchor = anchors
        .iter()
        .find(|a| a["kind"] == "tool_call")
        .expect("tool call anchor");
    assert_eq!(tool_anchor["transition_key"], json!("agent"));
    assert!(tool_anchor["task_id"].as_str().is_some());
}
