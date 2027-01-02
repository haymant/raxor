//! Task metrics rollup + ACP discovery (docs/RSI-COORDINATOR.md).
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

#[tokio::test]
async fn task_metrics_rollup_stats_and_workflow_leaves() {
    let (app, token, _state) = setup(true).await;
    // Workflow leaves are recorded automatically on settle.
    let mut def = linear_def();
    def["params"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name": "goal_id", "type": "string", "required": false}));
    let tpl = publish_template(&app, &token, def).await;
    let template_id = tpl["id"].as_str().unwrap().to_string();
    let conv = conversation(&app, &token).await;
    let (s, run) = call_headers(
        &app,
        "POST",
        "/api/v1/workflow-runs",
        Some(&token),
        Some(json!({"conversation_id": conv, "template_id": template_id,
                    "params": {"name": "li", "goal_id": "goal-1"}})),
        &[("idempotency-key", "metrics-run-1")],
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{run}");
    let run_id = run["workflow_run_id"].as_str().unwrap().to_string();
    wait_status(&app, &token, &run_id, &["completed"]).await;

    let (s, data) = call(
        &app,
        "GET",
        &format!("/api/v1/task-metrics?workflow_run_id={run_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{data}");
    assert_eq!(data["rollup"]["total"]["leaves"], json!(2), "{data}");
    assert_eq!(data["rollup"]["by_workflow"][0]["key"], json!(run_id));
    assert_eq!(data["rollup"]["by_conversation"][0]["key"], json!(conv));
    assert_eq!(data["rollup"]["by_goal"][0]["key"], json!("goal-1"));
    // Handler leaves report no tokens: unknown, not zero.
    assert_eq!(data["rollup"]["total"]["input_tokens"], Value::Null);

    // Handler/delegate contract ingestion + idempotency.
    let metric = json!({
        "id": "leaf-1", "workflow_run_id": run_id, "conversation_id": conv,
        "goal_id": "goal-1", "handler_key": "nip.extract",
        "task_kind": "extraction", "provider_kind": "acp",
        "provider_id": "copilot", "model": "gpt-x", "status": "completed",
        "duration_ms": 2000, "input_tokens": 100, "output_tokens": 50,
        "cost_amount": 0.25, "cost_currency": "USD",
        "quota_used": 1.0, "quota_unit": "premium_requests",
        "quality_score": 0.9, "qa_passed": true, "retries": 1
    });
    let (s, posted) = call(
        &app,
        "POST",
        "/api/v1/task-metrics",
        Some(&token),
        Some(metric.clone()),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{posted}");
    assert_eq!(posted["outcome"], json!("recorded"));
    let (s, dup) = call(
        &app,
        "POST",
        "/api/v1/task-metrics",
        Some(&token),
        Some(metric),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{dup}");
    assert_eq!(dup["outcome"], json!("duplicate"));

    let (s, data) = call(
        &app,
        "GET",
        "/api/v1/task-metrics?goal_id=goal-1",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{data}");
    assert_eq!(data["rollup"]["total"]["leaves"], json!(3));
    assert_eq!(data["rollup"]["total"]["input_tokens"], json!(100));
    assert_eq!(data["rollup"]["total"]["tokens_reported"], json!(1));
    assert_eq!(
        data["rollup"]["total"]["quota_used_by_unit"]["premium_requests"],
        json!(1.0)
    );
    let stats = data["provider_stats"].as_array().unwrap();
    let cop = stats
        .iter()
        .find(|s| s["provider_id"] == "copilot")
        .unwrap();
    assert_eq!(cop["task_kind"], json!("extraction"));
    assert!(cop["beta_mean"].as_f64().unwrap() > 0.6, "{cop}");
    assert!(cop["ucb"].as_f64().unwrap() >= cop["beta_mean"].as_f64().unwrap());

    // Invalid status rejected.
    let (s, _) = call(
        &app,
        "POST",
        "/api/v1/task-metrics",
        Some(&token),
        Some(
            json!({"id": "bad", "task_kind": "x", "provider_kind": "acp",
                    "status": "weird"}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn acp_discovery_lists_presets_health_and_quota_unknown() {
    std::env::set_var("RAXOR_ACP_PROXY", "1");
    let (app, token, _state) = setup(true).await;
    let (s, data) = call(&app, "GET", "/acp/v1/agents", Some(&token), None).await;
    std::env::remove_var("RAXOR_ACP_PROXY");
    assert_eq!(s, StatusCode::OK, "{data}");
    assert_eq!(data["schema"], json!("raxor.acp-discovery.v1"));
    let agents = data["agents"].as_array().unwrap();
    for id in ["copilot", "opencode", "antigravity"] {
        let a = agents
            .iter()
            .find(|a| a["id"] == id)
            .unwrap_or_else(|| panic!("{id} missing in {data}"));
        assert_eq!(a["endpoint"], json!(format!("/acp/v1/{id}")));
        assert!(
            ["cli_installed", "cli_missing"].contains(&a["health"].as_str().unwrap()),
            "{a}"
        );
        assert_eq!(a["quota"]["remaining"], Value::Null);
        assert_eq!(a["capabilities"]["preferred_delegate"], json!(true));
    }
    // Unauthenticated discovery is refused (run scope).
    std::env::set_var("RAXOR_ACP_PROXY", "1");
    let (s, _) = call(&app, "GET", "/acp/v1/agents", None, None).await;
    std::env::remove_var("RAXOR_ACP_PROXY");
    assert!(
        s == StatusCode::UNAUTHORIZED || s == StatusCode::FORBIDDEN,
        "{s}"
    );
}

#[tokio::test]
async fn workflow_auto_profile_routes_bottleneck_to_acp_and_records_metric() {
    let (app, token, _state) = setup(true).await;
    let conv = conversation(&app, &token).await;
    // profile_id=auto + extraction: RSI routing picks an ACP
    // profile (seeded fake agent in this VM) over local LLM.
    let def = json!({
        "schema_version": "raxor.workflow-template.v1",
        "places": [{"key": "start", "is_start": true},
                   {"key": "done", "is_end": true}],
        "transitions": [{"key": "agent", "handler_key": "raxor.agent_task",
            "args": {"profile_id": "auto", "task_kind": "extraction",
                     "goal_id": "goal-auto",
                     "instruction": "extract claims from the transcript"}}],
        "arcs": [{"from": "start", "to": "agent"},
                 {"from": "agent", "to": "done"}]
    });
    let tpl = publish_template(&app, &token, def).await;
    let template_id = tpl["id"].as_str().unwrap().to_string();
    let (s, run) = call_headers(
        &app,
        "POST",
        "/api/v1/workflow-runs",
        Some(&token),
        Some(json!({"conversation_id": conv, "template_id": template_id,
                    "params": {}})),
        &[("idempotency-key", "metrics-auto-1")],
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{run}");
    let run_id = run["workflow_run_id"].as_str().unwrap().to_string();
    wait_status(&app, &token, &run_id, &["completed"]).await;
    let (s, data) = call(
        &app,
        "GET",
        &format!("/api/v1/task-metrics?workflow_run_id={run_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{data}");
    let leaf = &data["items"][0];
    assert_eq!(leaf["task_kind"], json!("extraction"), "{data}");
    assert_eq!(leaf["provider_kind"], json!("acp"), "{data}");
    assert_eq!(leaf["goal_id"], json!("goal-auto"), "{data}");
    assert_eq!(leaf["status"], json!("completed"), "{data}");
}
