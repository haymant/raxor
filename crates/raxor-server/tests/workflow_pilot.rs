//! WORKFLOW-ADR Pilot acceptance (§15.8-12, conversion §15.13 is the
//! next wave): one ACP agent task in a deterministic graph with
//! pinned profile/session, bounded context, cross-linked anchors,
//! approval/elicitation gates, denial branch, retry preserving
//! attempts, unknown-effect reconciliation, durable cancellation
//! (requested vs confirmed), restart recovery (§12), and dynamic
//! expansion overlays (§7.4). Fake ACP agent only.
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

#[tokio::test(flavor = "multi_thread")]
async fn pilot_validate_transform_agent_artifact_complete() {
    // §14.6 pilot shape + §15.8/9: pinned profile revision/session,
    // bounded context (secret param not transmitted), anchors.
    let (app, token, state) = setup().await;
    // A newer profile revision exists; the template pins revision 1.
    raxor_server::db::execute(
        &state.pool,
        "INSERT INTO profiles (id, revision, name, agent_id, \
         approval_policy_id, created_at, updated_at) \
         VALUES ('default', 2, 'Default v2', 'fake', 'default', ?, ?)",
        &[
            json!(raxor_core::now_rfc3339()),
            json!(raxor_core::now_rfc3339()),
        ],
    )
    .await
    .unwrap();
    let def = json!({
        "schema_version": "raxor.workflow-template.v1",
        "params": [
            {"name": "name", "type": "string", "required": true},
            {"name": "api", "type": "secret_ref"}
        ],
        "places": [
            {"key": "start", "is_start": true},
            {"key": "checked"},
            {"key": "transformed"},
            {"key": "agent_done"},
            {"key": "done", "is_end": true}
        ],
        "transitions": [
            {"key": "validate", "handler_key": "builtin.validate",
             "args": {"required_pointers": ["/params/name"]}},
            {"key": "transform", "handler_key": "builtin.map",
             "args": {"set": {"stage": "transformed"}}},
            {"key": "agent", "handler_key": "raxor.agent_task",
             "args": {
                "profile_id": "default", "profile_revision": 1,
                "instruction": "use tool and write artifact",
                "context_policy": {
                    "include_params": ["name"],
                    "include_tokens": ["transformed"],
                    "max_bytes": 8192,
                    "history": {"mode": "none"}
                }
             }},
            {"key": "copy", "handler_key": "builtin.copy_artifact"}
        ],
        "arcs": [
            {"from": "start", "to": "validate"},
            {"from": "validate", "to": "checked"},
            {"from": "checked", "to": "transform"},
            {"from": "transform", "to": "transformed"},
            {"from": "transformed", "to": "agent"},
            {"from": "agent", "to": "agent_done"},
            {"from": "agent_done", "to": "copy"},
            {"from": "copy", "to": "done"}
        ]
    });
    let tpl = publish(&app, &token, def).await;
    let conv = conversation(&app, &token).await;
    let run_id = launch(
        &app,
        &token,
        &conv,
        &tpl,
        "pilot-happy",
        json!({"name": "li", "api": {"secret_ref": "vault://pilot-key"}}),
    )
    .await;
    let done = wait_status(&app, &token, &run_id, &["completed"]).await;

    let task = done["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["kind"] == "agent_task")
        .expect("agent task row")
        .clone();
    assert_eq!(task["status"], json!("completed"));
    assert_eq!(task["profile_id"], json!("default"));
    assert_eq!(task["profile_revision"], json!(1), "pinned, not latest");
    assert_eq!(task["agent_id"], json!("fake"));
    let session_record_id = task["session_record_id"].as_str().unwrap().to_string();
    let provider_run_id = task["run_id"].as_str().unwrap().to_string();
    assert_eq!(task["workflow_run_id"], json!(run_id));
    assert!(task["transition_execution_id"].is_string());
    // Bounded package: declared param/token only, no secret, no history.
    let package = &task["context_package_json"];
    assert_eq!(package["params"], json!({"name": "li"}));
    assert_eq!(
        package["tokens"]["transformed"]["stage"],
        json!("transformed")
    );
    assert_eq!(package["history"], json!([]));
    assert!(
        !package.to_string().contains("vault://pilot-key"),
        "secret reference value must not be transmitted: {package}"
    );
    assert_eq!(task["context_package_hash"].as_str().unwrap().len(), 64);
    // Provider run linked both ways, never via parent_run_id.
    let provider = done["provider_runs"].as_array().unwrap();
    assert_eq!(provider.len(), 1);
    assert_eq!(provider[0]["id"], json!(provider_run_id));
    assert_eq!(provider[0]["task_id"], task["id"]);
    assert_eq!(provider[0]["workflow_run_id"], json!(run_id));
    assert_eq!(provider[0]["acp_session_id"], json!(session_record_id));
    assert_eq!(provider[0]["profile_revision"], json!(1));
    assert!(provider[0]["parent_run_id"].is_null());
    assert_eq!(provider[0]["status"], json!("completed"));
    // Session record pinned and active with a real ACP session id.
    let sessions = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT * FROM acp_sessions WHERE id = ?",
        &[json!(session_record_id)],
    )
    .await
    .unwrap();
    assert_eq!(sessions[0]["status"], json!("active"));
    assert!(sessions[0]["acp_session_id"].as_str().is_some());
    // Tool calls + artifacts cross-linked.
    assert!(!done["tool_calls"].as_array().unwrap().is_empty());
    assert!(done["tool_calls"]
        .as_array()
        .unwrap()
        .iter()
        .all(|t| t["task_id"] == task["id"]
            && t["provider_run_id"] == json!(provider_run_id)
            && t["transition_execution_id"] == task["transition_execution_id"]));
    let artifacts = done["artifacts"].as_array().unwrap();
    assert_eq!(artifacts.len(), 1, "{artifacts:?}");
    assert_eq!(artifacts[0]["task_id"], task["id"]);
    assert_eq!(artifacts[0]["run_id"], json!(provider_run_id));
    // Copy step produced a copied artifact token at the end place.
    let end = done["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["place_key"] == "done" && t["state"] == "active")
        .expect("end token");
    assert_eq!(end["payload_json"]["copied"], json!(true));
    assert_eq!(
        end["payload_json"]["source_artifact_id"],
        artifacts[0]["id"]
    );
    let kinds = events(&state, &run_id);
    for want in [
        "AgentTaskStarted",
        "ToolCallObserved",
        "ArtifactCreated",
        "TransitionCompleted",
        "WorkflowRunCompleted",
    ] {
        assert!(kinds.iter().any(|k| k == want), "missing {want}: {kinds:?}");
    }
    // Assistant message anchored to the provider run.
    let messages = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT * FROM messages WHERE run_id = ?",
        &[json!(provider_run_id)],
    )
    .await
    .unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(
        messages[0]["content_json"]["workflow_run_id"],
        json!(run_id)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn approval_resumes_same_attempt_once_and_denial_branches() {
    // §15.10 approval + elicitation.
    let (app, token, state) = setup().await;
    let conv = conversation(&app, &token).await;

    // Approve: same attempt resumes, decision replay is idempotent.
    let tpl = publish(
        &app,
        &token,
        agent_def(json!({"instruction": "permission please"})),
    )
    .await;
    let run_id = launch(&app, &token, &conv, &tpl, "gate-approve", json!({})).await;
    let gate = wait_gate(&app, &token, &run_id, "approval").await;
    let approval_id = gate["id"].as_str().unwrap().to_string();
    for _ in 0..2 {
        let (s, decision) = call(
            &app,
            "POST",
            &format!("/api/v1/approvals/{approval_id}/decision"),
            &token,
            Some(json!({"decision": "allow_once"})),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{decision}");
        assert_eq!(decision["status"], json!("approved"));
        assert_eq!(decision["workflow_run_id"], json!(run_id));
    }
    let done = wait_status(&app, &token, &run_id, &["completed"]).await;
    let agent_execs: Vec<&Value> = done["transition_executions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["transition_key"] == "agent")
        .collect();
    assert_eq!(agent_execs.len(), 1, "resume must not create a new attempt");
    assert_eq!(agent_execs[0]["attempt"], json!(1));
    assert!(done["tool_calls"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["approval_id"] == json!(approval_id)));
    let kinds = events(&state, &run_id);
    assert_eq!(kinds.iter().filter(|k| *k == "GateRequested").count(), 1);
    assert_eq!(kinds.iter().filter(|k| *k == "GateDecided").count(), 1);

    // Elicitation accept resumes the same attempt with the answer.
    let tpl = publish(
        &app,
        &token,
        agent_def(json!({"instruction": "question please"})),
    )
    .await;
    let run_id = launch(&app, &token, &conv, &tpl, "gate-elicit", json!({})).await;
    let gate = wait_gate(&app, &token, &run_id, "elicitation").await;
    let elicitation_id = gate["id"].as_str().unwrap().to_string();
    let (s, answer) = call(
        &app,
        "POST",
        &format!("/api/v1/elicitations/{elicitation_id}/answer"),
        &token,
        Some(json!({"action": "accept", "content": {"scope": "workspace"}})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{answer}");
    assert_eq!(answer["workflow_run_id"], json!(run_id));
    let done = wait_status(&app, &token, &run_id, &["completed"]).await;
    let end = done["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["place_key"] == "done" && t["state"] == "active")
        .unwrap();
    assert!(
        end["payload_json"]["text"]
            .as_str()
            .unwrap()
            .contains("workspace"),
        "{end}"
    );

    // Denial follows the declared error_place branch.
    let def = json!({
        "schema_version": "raxor.workflow-template.v1",
        "places": [
            {"key": "start", "is_start": true},
            {"key": "main_done", "is_end": true},
            {"key": "recovery_in"},
            {"key": "done", "is_end": true}
        ],
        "transitions": [
            {"key": "agent", "handler_key": "raxor.agent_task",
             "args": {"instruction": "permission please", "on_denial": "branch"},
             "error_place": "recovery_in"},
            {"key": "recover", "handler_key": "builtin.map",
             "args": {"set": {"recovered": true}}}
        ],
        "arcs": [
            {"from": "start", "to": "agent"},
            {"from": "agent", "to": "main_done"},
            {"from": "recovery_in", "to": "recover"},
            {"from": "recover", "to": "done"}
        ]
    });
    let tpl = publish(&app, &token, def).await;
    let run_id = launch(&app, &token, &conv, &tpl, "gate-deny", json!({})).await;
    let gate = wait_gate(&app, &token, &run_id, "approval").await;
    let (s, _) = call(
        &app,
        "POST",
        &format!(
            "/api/v1/approvals/{}/decision",
            gate["id"].as_str().unwrap()
        ),
        &token,
        Some(json!({"decision": "deny"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let done = wait_status(&app, &token, &run_id, &["completed"]).await;
    let agent_exec = done["transition_executions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["transition_key"] == "agent")
        .unwrap()
        .clone();
    assert_eq!(agent_exec["status"], json!("failed"));
    assert_eq!(agent_exec["error_class"], json!("gate_denied"));
    let end = done["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["place_key"] == "done" && t["state"] == "active")
        .expect("recovery end token");
    assert_eq!(end["payload_json"]["recovered"], json!(true));
    assert!(events(&state, &run_id)
        .iter()
        .any(|k| k == "GateDeniedBranch"));
}

#[tokio::test(flavor = "multi_thread")]
async fn retry_preserves_attempts_and_unknown_effect_reconciles() {
    // §15.11.
    let (app, token, _state) = setup().await;
    let conv = conversation(&app, &token).await;

    let mut def = agent_def(json!({"instruction": "workflow-fail-first please"}));
    def["transitions"][0]["retry"] = json!({"max_attempts": 2, "backoff_ms": 1});
    let tpl = publish(&app, &token, def).await;
    let run_id = launch(&app, &token, &conv, &tpl, "retry-agent", json!({})).await;
    let done = wait_status(&app, &token, &run_id, &["completed"]).await;
    let execs = done["transition_executions"].as_array().unwrap();
    assert_eq!(execs.len(), 2, "prior attempt preserved: {execs:?}");
    assert_eq!(execs[0]["attempt"], json!(1));
    assert_eq!(execs[0]["status"], json!("failed"));
    assert_eq!(execs[0]["error_class"], json!("agent_error"));
    assert_eq!(execs[1]["attempt"], json!(2));
    assert_eq!(execs[1]["status"], json!("completed"));
    assert_eq!(done["provider_runs"].as_array().unwrap().len(), 2);
    assert_eq!(
        done["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["kind"] == "agent_task")
            .count(),
        2
    );

    // Unknown external effect: timeout with a hung tool call parks
    // for reconciliation even though retry budget remains.
    let mut def = agent_def(json!({"instruction": "workflow-hang please"}));
    def["transitions"][0]["timeout_ms"] = json!(400);
    def["transitions"][0]["retry"] = json!({"max_attempts": 3, "backoff_ms": 1});
    let tpl = publish(&app, &token, def).await;
    let run_id = launch(&app, &token, &conv, &tpl, "unknown-1", json!({})).await;
    let parked = wait_status(&app, &token, &run_id, &["needs_reconciliation"]).await;
    let execs = parked["transition_executions"].as_array().unwrap();
    assert_eq!(execs.len(), 1, "no blind replay: {execs:?}");
    assert_eq!(execs[0]["status"], json!("unknown"));
    assert_eq!(execs[0]["effect_status"], json!("unknown"));
    let execution_id = execs[0]["id"].as_str().unwrap().to_string();
    // Resolve as failed -> failure branch (run fails visibly).
    let (s, resolved) = call(
        &app,
        "POST",
        &format!("/api/v1/workflow-runs/{run_id}/executions/{execution_id}/resolve"),
        &token,
        Some(json!({"resolution": "mark_failed", "note": "checked manually"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{resolved}");
    let failed = wait_status(&app, &token, &run_id, &["failed"]).await;
    assert_eq!(
        failed["transition_executions"][0]["reconciliation_json"]["resolution"],
        json!("mark_failed")
    );
    // Idempotent replay of the same resolution.
    let (s, _) = call(
        &app,
        "POST",
        &format!("/api/v1/workflow-runs/{run_id}/executions/{execution_id}/resolve"),
        &token,
        Some(json!({"resolution": "mark_failed"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);

    // Resolve as completed with a supplied output.
    let run_id = launch(&app, &token, &conv, &tpl, "unknown-2", json!({})).await;
    let parked = wait_status(&app, &token, &run_id, &["needs_reconciliation"]).await;
    let execution_id = parked["transition_executions"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (s, _) = call(
        &app,
        "POST",
        &format!("/api/v1/workflow-runs/{run_id}/executions/{execution_id}/resolve"),
        &token,
        Some(json!({"resolution": "mark_completed",
                    "output": {"text": "verified manually"}})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let done = wait_status(&app, &token, &run_id, &["completed"]).await;
    let end = done["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["place_key"] == "done" && t["state"] == "active")
        .unwrap();
    assert_eq!(end["payload_json"]["text"], json!("verified manually"));
}

#[tokio::test(flavor = "multi_thread")]
async fn cancellation_requested_vs_confirmed_propagates_to_children() {
    // §15.12.
    let (app, token, _state) = setup().await;
    let conv = conversation(&app, &token).await;
    let tpl = publish(
        &app,
        &token,
        agent_def(json!({"instruction": "permission please"})),
    )
    .await;
    let run_id = launch(&app, &token, &conv, &tpl, "cancel-gate", json!({})).await;
    let _gate = wait_gate(&app, &token, &run_id, "approval").await;
    let (s, cancelled) = call(
        &app,
        "POST",
        &format!("/api/v1/workflow-runs/{run_id}/cancel"),
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{cancelled}");
    assert_eq!(cancelled["cancellation"]["state"], json!("requested"));
    assert!(cancelled["cancel_requested_at"].is_string());
    assert!(cancelled["cancel_confirmed_at"].is_null());
    let done = wait_status(&app, &token, &run_id, &["cancelled"]).await;
    assert_eq!(done["cancellation"]["state"], json!("confirmed"));
    assert!(done["cancel_confirmed_at"].is_string());
    assert!(done["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .all(|t| t["status"] == "cancelled"));
    assert!(done["provider_runs"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["status"] == "cancelled"));
    assert!(done["approvals"]
        .as_array()
        .unwrap()
        .iter()
        .all(|a| a["status"] == "cancelled"));
    assert!(done["pending_gates"].as_array().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn dynamic_expansion_overlay_executes_and_replays() {
    // §7.4 + §15 pilot expansion.
    let (app, token, state) = setup().await;
    let conv = conversation(&app, &token).await;
    let mut def = agent_def(json!({
        "instruction": "workflow-expand please", "expand": true
    }));
    def["bounds"] = json!({"max_tokens": 64, "max_dynamic_nodes": 16, "max_depth": 1});
    let tpl = publish(&app, &token, def).await;
    let run_id = launch(&app, &token, &conv, &tpl, "expand-1", json!({})).await;
    let done = wait_status(&app, &token, &run_id, &["completed"]).await;
    let overlays = done["expansion_overlays"].as_array().unwrap();
    assert_eq!(overlays.len(), 1);
    assert_eq!(
        overlays[0]["schema_version"],
        json!("raxor.workflow-expansion.v1")
    );
    assert!(overlays[0]["parent_transition_execution_id"].is_string());
    assert!(overlays[0]["event_sequence"].as_i64().unwrap() > 0);
    // Union definition carries children; pinned revision does not.
    let union_keys: Vec<&str> = done["definition"]["transitions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["key"].as_str())
        .collect();
    assert!(
        union_keys.iter().any(|k| k.ends_with("-alpha")),
        "{union_keys:?}"
    );
    assert!(
        union_keys.iter().any(|k| k.ends_with("-beta")),
        "{union_keys:?}"
    );
    assert!(
        union_keys.iter().any(|k| k.ends_with("-join")),
        "{union_keys:?}"
    );
    assert_eq!(
        done["pinned_definition"]["transitions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // Both children + join executed; beta is a nested agent task.
    let exec_keys: Vec<&str> = done["transition_executions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["status"] == "completed")
        .filter_map(|e| e["transition_key"].as_str())
        .collect();
    assert!(exec_keys.iter().any(|k| k.ends_with("-alpha")));
    assert!(exec_keys.iter().any(|k| k.ends_with("-beta")));
    assert!(exec_keys.iter().any(|k| k.ends_with("-join")));
    let beta_task = done["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| {
            t["kind"] == "agent_task"
                && t["context_package_json"]["transition_key"]
                    .as_str()
                    .map(|k| k.ends_with("-beta"))
                    .unwrap_or(false)
        })
        .expect("nested agent task");
    assert_eq!(beta_task["status"], json!("completed"));
    let end = done["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["place_key"] == "done" && t["state"] == "active")
        .unwrap();
    assert_eq!(end["payload_json"]["count"], json!(2));
    assert!(events(&state, &run_id).iter().any(|k| k == "GraphExpanded"));

    // Invalid child work is rejected typed; no overlay is stored.
    let mut def = agent_def(json!({
        "instruction": "workflow-expand-invalid please", "expand": true
    }));
    def["bounds"] = json!({"max_tokens": 64, "max_dynamic_nodes": 16, "max_depth": 1});
    let tpl = publish(&app, &token, def).await;
    let run_id = launch(&app, &token, &conv, &tpl, "expand-bad", json!({})).await;
    let failed = wait_status(&app, &token, &run_id, &["failed"]).await;
    assert_eq!(
        failed["transition_executions"][0]["error_class"],
        json!("expansion_invalid")
    );
    assert!(failed["expansion_overlays"].as_array().unwrap().is_empty());
}

// ---------- restart reconciliation fixtures (§12) ----------

struct Crafted {
    run_id: String,
    execution_id: String,
    task_id: String,
}

/// Insert a run with a stale (previous-epoch) claimed agent
/// execution, as a crashed server would leave it.
async fn craft_stale_claim(
    app: &axum::Router,
    token: &str,
    state: &AppState,
    conv: &str,
    def: Value,
    execution_status: &str,
    dispatched: bool,
) -> Crafted {
    let tpl = publish(app, token, def).await;
    let owner = raxor_server::db::fetch_one(
        &state.pool,
        "SELECT id FROM api_keys ORDER BY created_at LIMIT 1",
        &[],
    )
    .await
    .unwrap()
    .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let run_id = raxor_core::new_id();
    let execution_id = raxor_core::new_id();
    let task_id = raxor_core::new_id();
    let now = raxor_core::now_rfc3339();
    let exec = |sql: &'static str, binds: Vec<Value>| {
        let pool = state.pool.clone();
        async move {
            raxor_server::db::execute(&pool, sql, &binds).await.unwrap();
        }
    };
    exec(
        "INSERT INTO workflow_runs (id, owner_id, conversation_id, \
         workflow_template_id, workflow_template_revision_id, \
         template_revision, template_hash, status, params_json, \
         event_sequence, created_by, created_at, started_at) \
         VALUES (?,?,?,?,?,1,?,'running','{}',0,?,?,?)",
        vec![
            json!(run_id),
            json!(owner.clone()),
            json!(conv),
            tpl["id"].clone(),
            tpl["revision"]["id"].clone(),
            tpl["revision"]["content_hash"].clone(),
            json!(owner),
            json!(now.clone()),
            json!(now.clone()),
        ],
    )
    .await;
    exec(
        "INSERT INTO workflow_tokens (id, workflow_run_id, token_key, \
         place_key, state, payload_json, provenance_json, created_at, updated_at) \
         VALUES (?,?, 'initial:start', 'start', 'claimed', '{}', '{}', ?, ?)",
        vec![
            json!(raxor_core::new_id()),
            json!(run_id),
            json!(now.clone()),
            json!(now.clone()),
        ],
    )
    .await;
    exec(
        "INSERT INTO transition_executions (id, workflow_run_id, \
         transition_key, token_binding_key, attempt, status, handler_key, \
         handler_schema_version, claim_epoch, effect_status, \
         prompt_dispatched_at, created_at, started_at) \
         VALUES (?,?, 'agent', 'initial:start', 1, ?, 'raxor.agent_task', 1, \
                 'previous-epoch', ?, ?, ?, ?)",
        vec![
            json!(execution_id),
            json!(run_id),
            json!(execution_status),
            json!(if dispatched { "dispatched" } else { "intent" }),
            if dispatched {
                json!(now.clone())
            } else {
                Value::Null
            },
            json!(now.clone()),
            json!(now.clone()),
        ],
    )
    .await;
    exec(
        "INSERT INTO tasks (id, workflow_run_id, transition_execution_id, \
         kind, status, executor_key, input_json, created_at, started_at) \
         VALUES (?,?,?, 'agent_task', 'running', 'raxor.agent_task', ?, ?, ?)",
        vec![
            json!(task_id),
            json!(run_id),
            json!(execution_id),
            json!(json!({"transition_key": "agent",
                "inputs": [{"place": "start", "payload": {}}]})
            .to_string()),
            json!(now.clone()),
            json!(now),
        ],
    )
    .await;
    Crafted {
        run_id,
        execution_id,
        task_id,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_reconciliation_classifies_stale_claims() {
    // §12: safely retryable / queryable / waiting / unknown, and
    // resume after server restart (resume_workflow_runs is the
    // serve-path entry point).
    let (app, token, state) = setup().await;
    let conv = conversation(&app, &token).await;
    let echo_def = agent_def(json!({"instruction": "echo after restart"}));

    // Safely retryable: prompt never dispatched -> new attempt runs.
    let crafted = craft_stale_claim(
        &app,
        &token,
        &state,
        &conv,
        echo_def.clone(),
        "claimed",
        false,
    )
    .await;
    raxor_server::workflows::resume_workflow_runs(&state).await;
    let done = wait_status(&app, &token, &crafted.run_id, &["completed"]).await;
    let execs = done["transition_executions"].as_array().unwrap();
    assert_eq!(execs.len(), 2, "{execs:?}");
    assert_eq!(
        execs[0]["error_class"],
        json!("reconciled_safely_retryable")
    );
    assert_eq!(
        execs[0]["reconciliation_json"]["classification"],
        json!("safely_retryable")
    );
    assert_eq!(execs[1]["attempt"], json!(2));
    assert_eq!(execs[1]["status"], json!("completed"));

    // Queryable: provider result persisted -> harvested, no re-invoke.
    let crafted = craft_stale_claim(
        &app,
        &token,
        &state,
        &conv,
        echo_def.clone(),
        "claimed",
        true,
    )
    .await;
    let provider_id = raxor_core::new_id();
    let now = raxor_core::now_rfc3339();
    raxor_server::db::execute(
        &state.pool,
        "INSERT INTO runs (id, conversation_id, profile_id, \
         profile_revision, status, task_id, workflow_run_id, created_at, \
         started_at, completed_at) VALUES (?,?, 'default', 1, 'completed', \
         ?, ?, ?, ?, ?)",
        &[
            json!(provider_id),
            json!(conv),
            json!(crafted.task_id),
            json!(crafted.run_id),
            json!(now.clone()),
            json!(now.clone()),
            json!(now),
        ],
    )
    .await
    .unwrap();
    raxor_server::db::execute(
        &state.pool,
        "UPDATE tasks SET output_json = ?, run_id = ? WHERE id = ?",
        &[
            json!(json!({"text": "harvested result"}).to_string()),
            json!(provider_id),
            json!(crafted.task_id),
        ],
    )
    .await
    .unwrap();
    raxor_server::workflows::resume_workflow_runs(&state).await;
    let done = wait_status(&app, &token, &crafted.run_id, &["completed"]).await;
    assert_eq!(
        done["provider_runs"].as_array().unwrap().len(),
        1,
        "queryable harvest must not invoke the agent again"
    );
    let end = done["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["place_key"] == "done" && t["state"] == "active")
        .unwrap();
    assert_eq!(end["payload_json"]["text"], json!("harvested result"));

    // Unknown: dispatched, no persisted result -> parked, then an
    // explicit resolve-retry runs a new attempt.
    let crafted = craft_stale_claim(
        &app,
        &token,
        &state,
        &conv,
        echo_def.clone(),
        "claimed",
        true,
    )
    .await;
    raxor_server::workflows::resume_workflow_runs(&state).await;
    let parked = wait_status(&app, &token, &crafted.run_id, &["needs_reconciliation"]).await;
    assert_eq!(
        parked["transition_executions"][0]["status"],
        json!("unknown")
    );
    assert!(parked["provider_runs"].as_array().unwrap().is_empty());
    let (s, _) = call(
        &app,
        "POST",
        &format!(
            "/api/v1/workflow-runs/{}/executions/{}/resolve",
            crafted.run_id, crafted.execution_id
        ),
        &token,
        Some(json!({"resolution": "retry", "note": "operator verified safe"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let done = wait_status(&app, &token, &crafted.run_id, &["completed"]).await;
    let execs = done["transition_executions"].as_array().unwrap();
    assert_eq!(execs.len(), 2);
    assert_eq!(execs[0]["status"], json!("reconciled_retry"));
    assert_eq!(execs[1]["attempt"], json!(2));
    assert_eq!(execs[1]["status"], json!("completed"));

    // Waiting for user: pending gate survives restart; denial then
    // follows the declared branch without the dead prompt.
    let denial_def = json!({
        "schema_version": "raxor.workflow-template.v1",
        "places": [
            {"key": "start", "is_start": true},
            {"key": "main_done", "is_end": true},
            {"key": "recovery_in"},
            {"key": "done", "is_end": true}
        ],
        "transitions": [
            {"key": "agent", "handler_key": "raxor.agent_task",
             "args": {"instruction": "permission please"},
             "error_place": "recovery_in"},
            {"key": "recover", "handler_key": "builtin.map",
             "args": {"set": {"recovered": true}}}
        ],
        "arcs": [
            {"from": "start", "to": "agent"},
            {"from": "agent", "to": "main_done"},
            {"from": "recovery_in", "to": "recover"},
            {"from": "recover", "to": "done"}
        ]
    });
    let crafted = craft_stale_claim(
        &app,
        &token,
        &state,
        &conv,
        denial_def,
        "waiting_gate",
        true,
    )
    .await;
    let approval_id = raxor_core::new_id();
    raxor_server::db::execute(
        &state.pool,
        "INSERT INTO approvals (id, conversation_id, workflow_run_id, \
         task_id, transition_execution_id, tool_call_id, capability, \
         target_json, status, policy_revision, created_at) \
         VALUES (?,?,?,?,?, 'tc-1', 'shell.exec', '{}', 'pending', 1, ?)",
        &[
            json!(approval_id),
            json!(conv),
            json!(crafted.run_id),
            json!(crafted.task_id),
            json!(crafted.execution_id),
            json!(raxor_core::now_rfc3339()),
        ],
    )
    .await
    .unwrap();
    raxor_server::db::execute(
        &state.pool,
        "UPDATE workflow_runs SET status = 'waiting_gate' WHERE id = ?",
        &[json!(crafted.run_id)],
    )
    .await
    .unwrap();
    raxor_server::workflows::resume_workflow_runs(&state).await;
    let waiting = snapshot(&app, &token, &crafted.run_id).await;
    assert_eq!(waiting["status"], json!("waiting_gate"));
    assert_eq!(waiting["pending_gates"].as_array().unwrap().len(), 1);
    let (s, _) = call(
        &app,
        "POST",
        &format!("/api/v1/approvals/{approval_id}/decision"),
        &token,
        Some(json!({"decision": "deny"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let done = wait_status(&app, &token, &crafted.run_id, &["completed"]).await;
    assert!(done["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["place_key"] == "done"
            && t["state"] == "active"
            && t["payload_json"]["recovered"] == json!(true)));
    assert!(events(&state, &crafted.run_id)
        .iter()
        .any(|k| k == "GateDeniedBranch"));
}
