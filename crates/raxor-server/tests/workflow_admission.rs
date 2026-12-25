//! WORKFLOW-ADR Wave R5: resource-aware admission (§10 R5, §15.19-20).
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use raxor_server::{build_state, config::Config, router, AppState};
use serde_json::{json, Value};
use tower::ServiceExt;

async fn setup(enabled: bool) -> (axum::Router, String, AppState) {
    let dir = std::env::temp_dir().join(format!("raxor-wf1-{}", raxor_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = Config {
        database_url: format!("sqlite://{}/raxor.db", dir.display()),
        lake_dir: dir.join("lake"),
        admin_api_key: None,
        bootstrap_keys_env: None,
        public_origin: None,
        bind: "127.0.0.1:0".into(),
        fake_agent_bin: std::env::var("RAXOR_FAKE_AGENT_BIN").unwrap_or_else(|_| {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/debug/raxor-fake-agent")
                .to_string_lossy()
                .to_string()
        }),
        acp_tunnel_token: None,
        remote_acp_url: None,
        max_artifact_bytes: 1024 * 1024,
        workflows_enabled: enabled,
        resource_sample_interval_ms: 2000,
        admission_memory_bytes: None,
        admission_vram_bytes: None,
        admission_allow_unknown: false,
        local_model_margin_bytes: 1536 * 1024 * 1024,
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
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    call_headers(app, method, uri, token, body, &[]).await
}

async fn call_headers(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
    headers: &[(&str, &str)],
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        req = req.header("authorization", format!("Bearer {t}"));
    }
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
    let bytes = axum::body::to_bytes(res.into_body(), 4 << 20)
        .await
        .unwrap();
    let v: Value =
        serde_json::from_slice(&bytes).unwrap_or(json!({"raw": String::from_utf8_lossy(&bytes)}));
    (status, v)
}

fn linear_def() -> Value {
    json!({
        "schema_version": "raxor.workflow-template.v1",
        "params": [{"name": "name", "type": "string", "required": true}],
        "places": [
            {"key": "start", "is_start": true},
            {"key": "checked"},
            {"key": "done", "is_end": true}
        ],
        "transitions": [
            {"key": "validate", "handler_key": "builtin.validate",
             "args": {"required_pointers": ["/params/name"]}},
            {"key": "map", "handler_key": "builtin.map",
             "output_mappings": [
                {"to": "/greeting", "from": "/params/name"},
                {"to": "/kind", "literal": "demo"}
             ]}
        ],
        "arcs": [
            {"from": "start", "to": "validate"},
            {"from": "validate", "to": "checked"},
            {"from": "checked", "to": "map"},
            {"from": "map", "to": "done"}
        ]
    })
}

async fn conversation(app: &axum::Router, token: &str) -> String {
    let (s, conv) = call(
        app,
        "POST",
        "/api/v1/conversations",
        Some(token),
        Some(json!({"title": "wf"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{conv}");
    conv["id"].as_str().unwrap().to_string()
}

async fn publish_template(app: &axum::Router, token: &str, def: Value) -> Value {
    let (s, tpl) = call(
        app,
        "POST",
        "/api/v1/workflow-templates",
        Some(token),
        Some(json!({"name": "demo", "definition": def, "publish": true})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{tpl}");
    tpl
}

async fn wait_status(app: &axum::Router, token: &str, run_id: &str, want: &[&str]) -> Value {
    for _ in 0..200 {
        let (s, run) = call(
            app,
            "GET",
            &format!("/api/v1/workflow-runs/{run_id}"),
            Some(token),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{run}");
        if want.contains(&run["status"].as_str().unwrap_or("")) {
            return run;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("run {run_id} never reached {want:?}");
}

async fn setup_admission(memory_bytes: Option<u64>) -> (axum::Router, String, AppState) {
    let dir = std::env::temp_dir().join(format!("raxor-adm-{}", raxor_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = Config {
        database_url: format!("sqlite://{}/raxor.db", dir.display()),
        lake_dir: dir.join("lake"),
        admin_api_key: None,
        bootstrap_keys_env: None,
        public_origin: None,
        bind: "127.0.0.1:0".into(),
        fake_agent_bin: std::env::var("RAXOR_FAKE_AGENT_BIN").unwrap_or_else(|_| {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/debug/raxor-fake-agent")
                .to_string_lossy()
                .to_string()
        }),
        acp_tunnel_token: None,
        remote_acp_url: None,
        max_artifact_bytes: 1024 * 1024,
        workflows_enabled: true,
        resource_sample_interval_ms: 2000,
        admission_memory_bytes: memory_bytes,
        admission_vram_bytes: None,
        admission_allow_unknown: false,
        local_model_margin_bytes: 1536 * 1024 * 1024,
    };
    let state = build_state(cfg).await.unwrap();
    let token = std::fs::read_to_string(dir.join("lake/bootstrap-api-key.txt"))
        .unwrap()
        .trim()
        .to_string();
    (router(state.clone()), token, state)
}

fn resource_def(resources: Value, policy: Option<Value>) -> Value {
    let mut def = json!({
        "schema_version": "raxor.workflow-template.v1",
        "places": [{"key": "start", "is_start": true},
                   {"key": "done", "is_end": true}],
        "transitions": [{
            "key": "map", "handler_key": "builtin.map",
            "args": {"set": {"ok": true}},
            "resources": resources
        }],
        "arcs": [{"from": "start", "to": "map"},
                 {"from": "map", "to": "done"}]
    });
    if let Some(policy) = policy {
        def["resource_policy"] = policy;
    }
    def
}

async fn launch_body(
    app: &axum::Router,
    token: &str,
    conv: &str,
    template_id: &str,
    key: &str,
    extra: Value,
) -> (StatusCode, Value) {
    let mut body = json!({
        "conversation_id": conv, "template_id": template_id, "params": {}
    });
    if let (Some(obj), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
        for (k, v) in extra {
            obj.insert(k.clone(), v.clone());
        }
    }
    call_headers(
        app,
        "POST",
        "/api/v1/workflow-runs",
        Some(token),
        Some(body),
        &[("idempotency-key", key)],
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn admit_declared_resources_persists_explainable_decision() {
    let (app, token, _state) = setup_admission(Some(1_000_000_000)).await;
    let conv = conversation(&app, &token).await;
    let tpl = publish_template(
        &app,
        &token,
        resource_def(
            json!({"memory_request_bytes": 100_000_000u64, "cpu_class": "standard"}),
            Some(json!({"hard_memory_limit_bytes": 500_000_000u64})),
        ),
    )
    .await;
    let (s, run) = launch_body(
        &app,
        &token,
        &conv,
        tpl["id"].as_str().unwrap(),
        "adm-admit",
        json!({}),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{run}");
    let run_id = run["workflow_run_id"].as_str().unwrap().to_string();
    let done = wait_status(&app, &token, &run_id, &["completed"]).await;
    let decisions = done["admission_decisions"].as_array().unwrap();
    assert!(decisions.len() >= 2, "{decisions:?}"); // preflight + transition
    assert!(decisions.iter().all(|d| d["outcome"] == "admit"));
    let decision = &decisions[0]["decision_json"];
    assert_eq!(
        decision["request"]["memory_request_bytes"],
        json!(100_000_000u64)
    );
    assert_eq!(
        decision["policy"]["hard_memory_limit_bytes"],
        json!(500_000_000u64)
    );
    assert_eq!(
        decision["capacity"]["available_memory_bytes"],
        json!(1_000_000_000u64)
    );
    assert!(!decision["reasons"].as_array().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn reject_and_require_decision_at_create_with_override_audit() {
    let (app, token, _state) = setup_admission(Some(100_000_000)).await;
    let conv = conversation(&app, &token).await;

    // Insufficient capacity + queue_policy=reject -> 409 reject.
    let tpl = publish_template(
        &app,
        &token,
        resource_def(
            json!({"memory_request_bytes": 500_000_000u64, "queue_policy": "reject"}),
            None,
        ),
    )
    .await;
    let (s, body) = launch_body(
        &app,
        &token,
        &conv,
        tpl["id"].as_str().unwrap(),
        "adm-reject",
        json!({}),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["admission"]["outcome"], json!("reject"));
    assert_eq!(
        body["admission"]["reasons"][0]["code"],
        json!("insufficient_capacity")
    );

    // Provider capability policy -> non-overridable reject.
    let tpl = publish_template(
        &app,
        &token,
        resource_def(
            json!({"provider_id": "other-provider"}),
            Some(json!({"allowed_providers": ["fake"]})),
        ),
    )
    .await;
    let (s, body) = launch_body(
        &app,
        &token,
        &conv,
        tpl["id"].as_str().unwrap(),
        "adm-provider",
        json!({}),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["admission"]["overridable"], json!(false));

    // Unknown VRAM telemetry -> require user decision; audited
    // override at create lets the run proceed.
    let tpl = publish_template(
        &app,
        &token,
        resource_def(json!({"gpu_vram_request_bytes": 1_000_000u64}), None),
    )
    .await;
    let template_id = tpl["id"].as_str().unwrap().to_string();
    let (s, body) = launch_body(&app, &token, &conv, &template_id, "adm-vram", json!({})).await;
    assert_eq!(s, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["admission"]["outcome"], json!("require_user_decision"));
    assert_eq!(
        body["admission"]["reasons"][0]["code"],
        json!("telemetry_unknown")
    );
    let (s, run) = launch_body(
        &app,
        &token,
        &conv,
        &template_id,
        "adm-vram-override",
        json!({"admission_override_reason": "local GPU verified manually"}),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{run}");
    let run_id = run["workflow_run_id"].as_str().unwrap().to_string();
    let done = wait_status(&app, &token, &run_id, &["completed"]).await;
    let overridden: Vec<&Value> = done["admission_decisions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| !d["override_by"].is_null())
        .collect();
    assert_eq!(overridden.len(), 1, "{:?}", done["admission_decisions"]);
    assert_eq!(
        overridden[0]["override_reason"],
        json!("local GPU verified manually")
    );
    assert!(overridden[0]["override_at"].is_string());
}

#[tokio::test(flavor = "multi_thread")]
async fn queue_on_concurrency_then_admit_when_slot_frees() {
    let (app, token, state) = setup_admission(Some(1_000_000_000)).await;
    let conv = conversation(&app, &token).await;
    let tpl = publish_template(
        &app,
        &token,
        resource_def(json!({"concurrency_limit": 1}), None),
    )
    .await;
    let template_id = tpl["id"].as_str().unwrap().to_string();
    let revision_id = tpl["revision"]["id"].as_str().unwrap().to_string();
    // Another claimed execution occupies the single slot.
    raxor_server::db::execute(
        &state.pool,
        "INSERT INTO workflow_runs (id, owner_id, conversation_id, \
         workflow_template_id, workflow_template_revision_id, \
         template_revision, template_hash, status, created_at) \
         VALUES ('other-run', 'bootstrap', ?, ?, ?, 1, 'hash', 'running', ?)",
        &[
            json!(conv),
            json!(template_id),
            json!(revision_id),
            json!(raxor_core::now_rfc3339()),
        ],
    )
    .await
    .unwrap();
    raxor_server::db::execute(
        &state.pool,
        "INSERT INTO transition_executions (id, workflow_run_id, \
         transition_key, token_binding_key, attempt, status, \
         handler_key, created_at) \
         VALUES ('other-exec', 'other-run', 'map', 'b', 1, 'claimed', \
                 'builtin.map', ?)",
        &[json!(raxor_core::now_rfc3339())],
    )
    .await
    .unwrap();
    // Preflight queues (run created); transition gate queues too.
    let (s, run) = launch_body(&app, &token, &conv, &template_id, "adm-queue", json!({})).await;
    assert_eq!(s, StatusCode::CREATED, "{run}");
    let run_id = run["workflow_run_id"].as_str().unwrap().to_string();
    let mut saw_queue = false;
    for _ in 0..100 {
        let (s, snap) = call(
            &app,
            "GET",
            &format!("/api/v1/workflow-runs/{run_id}"),
            Some(&token),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        if snap["admission_decisions"]
            .as_array()
            .map(|ds| ds.iter().any(|d| d["outcome"] == "queue"))
            .unwrap_or(false)
        {
            saw_queue = true;
            assert_ne!(snap["status"], json!("completed"));
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(saw_queue, "run never queued on concurrency");
    // Free the slot: queued transition admits and completes.
    raxor_server::db::execute(
        &state.pool,
        "UPDATE transition_executions SET status = 'completed' \
         WHERE id = 'other-exec'",
        &[],
    )
    .await
    .unwrap();
    let done = wait_status(&app, &token, &run_id, &["completed"]).await;
    let outcomes: Vec<&str> = done["admission_decisions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d["outcome"].as_str())
        .collect();
    assert!(outcomes.contains(&"queue"), "{outcomes:?}");
    assert!(outcomes.contains(&"admit"), "{outcomes:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn parked_require_decision_override_endpoint_audit() {
    // Capacity fits at create; a lease inserted during the
    // transition delay makes the gate require a user decision.
    let (app, token, state) = setup_admission(Some(1_000_000_000)).await;
    let conv = conversation(&app, &token).await;
    let mut def = resource_def(
        json!({
            "memory_request_bytes": 600_000_000u64,
            "queue_policy": "require_user_decision"
        }),
        None,
    );
    def["transitions"][0]["delay_ms"] = json!(600);
    let tpl = publish_template(&app, &token, def).await;
    let template_id = tpl["id"].as_str().unwrap().to_string();
    let revision_id = tpl["revision"]["id"].as_str().unwrap().to_string();
    let (s, run) = launch_body(&app, &token, &conv, &template_id, "adm-park", json!({})).await;
    assert_eq!(s, StatusCode::CREATED, "{run}");
    let run_id = run["workflow_run_id"].as_str().unwrap().to_string();
    // Lease 600MB to another claimed execution before the gate.
    raxor_server::db::execute(
        &state.pool,
        "INSERT INTO workflow_runs (id, owner_id, conversation_id, \
         workflow_template_id, workflow_template_revision_id, \
         template_revision, template_hash, status, created_at) \
         VALUES ('lease-run', 'bootstrap', ?, ?, ?, 1, 'hash', 'running', ?)",
        &[
            json!(conv),
            json!(template_id),
            json!(revision_id),
            json!(raxor_core::now_rfc3339()),
        ],
    )
    .await
    .unwrap();
    raxor_server::db::execute(
        &state.pool,
        "INSERT INTO transition_executions (id, workflow_run_id, \
         transition_key, token_binding_key, attempt, status, \
         handler_key, created_at) \
         VALUES ('lease-exec', 'lease-run', 'map', 'b', 1, 'claimed', \
                 'builtin.map', ?)",
        &[json!(raxor_core::now_rfc3339())],
    )
    .await
    .unwrap();
    raxor_server::db::execute(
        &state.pool,
        "INSERT INTO admission_decisions (id, workflow_run_id, \
         transition_execution_id, outcome, reasons_json, decision_json, \
         overridable, created_at) VALUES ('lease-decision', 'lease-run', \
         'lease-exec', 'admit', '[]', ?, 0, ?)",
        &[
            json!(json!({"effective_memory_request_bytes": 600_000_000u64}).to_string()),
            json!(raxor_core::now_rfc3339()),
        ],
    )
    .await
    .unwrap();
    // Wait for the parked admission gate.
    let mut decision_id = String::new();
    for _ in 0..200 {
        let (s, snap) = call(
            &app,
            "GET",
            &format!("/api/v1/workflow-runs/{run_id}"),
            Some(&token),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        if let Some(gate) = snap["pending_gates"]
            .as_array()
            .and_then(|g| g.iter().find(|g| g["kind"] == "admission"))
        {
            decision_id = gate["id"].as_str().unwrap().to_string();
            assert_eq!(snap["status"], json!("waiting_gate"));
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(!decision_id.is_empty(), "admission gate never parked");
    // Override without reason is refused; with reason it audits
    // and the same attempt proceeds.
    let (s, _) = call(
        &app,
        "POST",
        &format!("/api/v1/workflow-runs/{run_id}/admission/{decision_id}/override"),
        Some(&token),
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, body) = call(
        &app,
        "POST",
        &format!("/api/v1/workflow-runs/{run_id}/admission/{decision_id}/override"),
        Some(&token),
        Some(json!({"reason": "lease holder is idle; proceed"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(
        body["override_reason"],
        json!("lease holder is idle; proceed")
    );
    let done = wait_status(&app, &token, &run_id, &["completed"]).await;
    let decision = done["admission_decisions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["id"] == json!(decision_id))
        .unwrap()
        .clone();
    assert!(!decision["override_by"].is_null());
    assert_eq!(
        decision["override_reason"],
        json!("lease holder is idle; proceed")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn estimator_fills_missing_request_only_with_enough_samples() {
    let (app, token, state) = setup_admission(Some(1_000_000_000)).await;
    let conv = conversation(&app, &token).await;
    // Declared cpu_class but no memory request: estimator may fill.
    let tpl = publish_template(
        &app,
        &token,
        resource_def(json!({"cpu_class": "standard"}), None),
    )
    .await;
    let template_id = tpl["id"].as_str().unwrap().to_string();
    let revision_id = tpl["revision"]["id"].as_str().unwrap().to_string();
    // Seed 25 historical tasks for builtin.map with child RSS.
    raxor_server::db::execute(
        &state.pool,
        "INSERT INTO workflow_runs (id, owner_id, conversation_id, \
         workflow_template_id, workflow_template_revision_id, \
         template_revision, template_hash, status, created_at) \
         VALUES ('hist-run', 'bootstrap', ?, ?, ?, 1, 'hash', 'completed', ?)",
        &[
            json!(conv),
            json!(template_id),
            json!(revision_id),
            json!(raxor_core::now_rfc3339()),
        ],
    )
    .await
    .unwrap();
    for i in 0..25 {
        raxor_server::db::execute(
            &state.pool,
            "INSERT INTO transition_executions (id, workflow_run_id, \
             transition_key, token_binding_key, attempt, status, \
             handler_key, created_at) VALUES (?, 'hist-run', 'map', ?, 1, \
             'completed', 'builtin.map', ?)",
            &[
                json!(format!("hist-exec-{i}")),
                json!(format!("b{i}")),
                json!(raxor_core::now_rfc3339()),
            ],
        )
        .await
        .unwrap();
        raxor_server::db::execute(
            &state.pool,
            "INSERT INTO tasks (id, workflow_run_id, \
             transition_execution_id, kind, status, created_at) \
             VALUES (?, 'hist-run', ?, 'deterministic_handler', \
             'completed', ?)",
            &[
                json!(format!("hist-task-{i}")),
                json!(format!("hist-exec-{i}")),
                json!(raxor_core::now_rfc3339()),
            ],
        )
        .await
        .unwrap();
        raxor_server::db::execute(
            &state.pool,
            "INSERT INTO resource_samples (id, task_id, workflow_run_id, \
             process_scope, sampled_at, sampled_at_ms, source, validity, \
             rss_bytes, created_at) VALUES (?, ?, 'hist-run', \
             'child_pid_tree', ?, ?, 'test', 'valid', ?, ?)",
            &[
                json!(format!("hist-sample-{i}")),
                json!(format!("hist-task-{i}")),
                json!(raxor_core::now_rfc3339()),
                json!(1_700_000_000_000i64 + i),
                json!(50_000_000i64 + i * 1000),
                json!(raxor_core::now_rfc3339()),
            ],
        )
        .await
        .unwrap();
    }
    let (s, run) = launch_body(&app, &token, &conv, &template_id, "adm-est", json!({})).await;
    assert_eq!(s, StatusCode::CREATED, "{run}");
    let run_id = run["workflow_run_id"].as_str().unwrap().to_string();
    let done = wait_status(&app, &token, &run_id, &["completed"]).await;
    let with_estimate: Vec<&Value> = done["admission_decisions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["estimator_sample_count"] == json!(25))
        .collect();
    assert!(!with_estimate.is_empty(), "{:?}", done["admission_decisions"]);
    assert_eq!(
        with_estimate[0]["estimator_version"],
        json!("estimator.v1")
    );
    assert!(
        with_estimate[0]["decision_json"]["effective_memory_request_bytes"]
            .as_u64()
            .unwrap()
            >= 50_000_000
    );
}
