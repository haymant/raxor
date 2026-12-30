//! WORKFLOW-ADR Wave R3: usage accounting (§10 R3, §15.18).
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
async fn usage_records_idempotent_reconcile_and_snapshot_not_summed() {
    let (app, token, _state) = setup(true).await;
    let tpl = publish_template(&app, &token, linear_def()).await;
    let template_id = tpl["id"].as_str().unwrap().to_string();
    let conv = conversation(&app, &token).await;
    let (s, run) = call_headers(
        &app,
        "POST",
        "/api/v1/workflow-runs",
        Some(&token),
        Some(json!({
            "conversation_id": conv, "template_id": template_id,
            "params": {"name": "li"}
        })),
        &[("idempotency-key", "usage-run-1")],
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{run}");
    let run_id = run["workflow_run_id"].as_str().unwrap().to_string();
    let done = wait_status(&app, &token, &run_id, &["completed"]).await;
    let task_id = done["tasks"][0]["id"].as_str().unwrap().to_string();
    // No usage yet: unknown, not zero.
    assert_eq!(done["usage"]["stats"]["input_tokens"], Value::Null);
    assert_eq!(done["usage"]["stats"]["completeness"], json!("unknown"));
    // No provider count yet: last_context is null, not zero.
    let (s, conv_usage) = call(
        &app,
        "GET",
        &format!("/api/v1/conversations/{conv}/usage"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{conv_usage}");
    assert_eq!(conv_usage["last_context"], Value::Null);

    let delta = json!({
        "usage_id": "req-1", "task_id": task_id, "run_id": "provider-run-1",
        "workflow_run_id": run_id, "workflow_template_id": template_id,
        "conversation_id": conv, "request_order": 1, "timestamp_ms": 1000,
        "provider_id": "provider-a", "model": "model-a", "api": "responses",
        "input_tokens": 120, "output_tokens": 30, "cached_tokens": 20,
        "input_budget": 8192, "output_budget": 1024,
        "semantics": "delta", "accounting_source": "provider_reported",
        "completeness": "unknown"
    });
    let (s, posted) = call(
        &app,
        "POST",
        "/api/v1/usage-records",
        Some(&token),
        Some(delta.clone()),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{posted}");
    assert_eq!(posted["outcome"], json!("recorded"));
    // Completeness derived server-side, not trusted from caller.
    assert_eq!(posted["record"]["completeness"], json!("complete"));
    // Duplicate is idempotent.
    let (s, dup) = call(
        &app,
        "POST",
        "/api/v1/usage-records",
        Some(&token),
        Some(delta),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{dup}");
    assert_eq!(dup["outcome"], json!("duplicate"));

    // Partial delta (output missing) + two ACP-style snapshots.
    for body in [
        json!({
            "usage_id": "req-2", "task_id": task_id,
            "workflow_run_id": run_id, "workflow_template_id": template_id,
            "conversation_id": conv, "request_order": 2, "timestamp_ms": 2000,
            "provider_id": "provider-a", "model": "model-a",
            "input_tokens": 80, "semantics": "delta",
            "accounting_source": "estimated", "completeness": "complete"
        }),
        json!({
            "usage_id": "snap-1", "workflow_run_id": run_id,
            "conversation_id": conv, "request_order": 3, "timestamp_ms": 3000,
            "context_used_tokens": 500, "context_size_tokens": 2000,
            "cost_amount": 1.5, "cost_currency": "USD",
            "semantics": "snapshot",
            "accounting_source": "provider_reported",
            "completeness": "complete"
        }),
        json!({
            "usage_id": "snap-2", "workflow_run_id": run_id,
            "conversation_id": conv, "request_order": 4, "timestamp_ms": 4000,
            "context_used_tokens": 900, "context_size_tokens": 2000,
            "cost_amount": 2.5, "cost_currency": "USD",
            "semantics": "snapshot",
            "accounting_source": "provider_reported",
            "completeness": "complete"
        }),
    ] {
        let (s, posted) = call(
            &app,
            "POST",
            "/api/v1/usage-records",
            Some(&token),
            Some(body),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{posted}");
        assert_eq!(posted["outcome"], json!("recorded"));
    }

    let (s, list) = call(
        &app,
        "GET",
        &format!("/api/v1/usage-records?workflow_run_id={run_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{list}");
    let stats = &list["stats"];
    assert_eq!(stats["request_count"], json!(4));
    assert_eq!(stats["delta_request_count"], json!(2));
    assert_eq!(stats["snapshot_count"], json!(2));
    // Deltas summed (120+80); snapshots (500, 900) never summed in.
    assert_eq!(stats["input_tokens"], json!(200));
    assert_eq!(stats["output_tokens"], json!(30));
    assert_eq!(stats["output_complete"], json!(false));
    assert_eq!(stats["cached_tokens"], json!(20));
    assert_eq!(stats["completeness"], json!("partial"));
    assert_eq!(stats["provider_reported_requests"], json!(3));
    assert_eq!(stats["estimated_requests"], json!(1));
    assert_eq!(stats["latest_snapshot"]["context_used_tokens"], json!(900));
    assert_eq!(stats["latest_snapshot"]["cost_amount"], json!(2.5));
    assert_eq!(stats["cost_delta_totals"], json!([]));
    // Per-task/run/workflow/conversation views reconcile.
    assert_eq!(list["reconciliation"]["reconciles"], json!(true));
    assert_eq!(
        list["reconciliation"]["by_task"][&task_id]["input_tokens"],
        json!(200)
    );
    assert_eq!(
        list["reconciliation"]["by_conversation"][&conv]["input_tokens"],
        json!(200)
    );
    assert_eq!(
        list["reconciliation"]["by_workflow_template"][&template_id]["input_tokens"],
        json!(200)
    );

    // Snapshot embeds the same summary.
    let (s, snap) = call(
        &app,
        "GET",
        &format!("/api/v1/workflow-runs/{run_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(snap["usage"]["stats"]["input_tokens"], json!(200));
    assert_eq!(snap["usage"]["reconciles"], json!(true));
    assert_eq!(snap["usage_records"].as_array().unwrap().len(), 4);

    // Conversation usage carries request-level stats alongside the
    // legacy snapshot ledger totals.
    let (s, conv_usage) = call(
        &app,
        "GET",
        &format!("/api/v1/conversations/{conv}/usage"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{conv_usage}");
    assert_eq!(
        conv_usage["request_usage"]["stats"]["input_tokens"],
        json!(200)
    );
    // last_context (composer ring after reload): the latest
    // provider-reported delta row (req-1, 120 tokens). The later
    // estimated row (req-2) and the ACP snapshots must not be
    // relabelled as the provider count.
    assert_eq!(
        conv_usage["last_context"],
        json!({
            "tokens": 120, "source": "provider_reported",
            "model": "model-a", "timestamp_ms": 1000,
            "request_order": 1,
        })
    );

    // Unknown workflow run dimension is rejected, not stored.
    let (s, _) = call(
        &app,
        "POST",
        "/api/v1/usage-records",
        Some(&token),
        Some(json!({
            "usage_id": "bad-1", "workflow_run_id": "nope",
            "request_order": 1, "input_tokens": 1,
            "accounting_source": "estimated", "completeness": "partial"
        })),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn acp_usage_update_becomes_snapshot_record_not_delta() {
    let (app, token, state) = setup(true).await;
    let conv = conversation(&app, &token).await;
    // Provider run row (as the bridge would have created it).
    raxor_server::db::execute(
        &state.pool,
        "INSERT INTO runs (id, conversation_id, profile_id, \
         profile_revision, status, created_at) VALUES (?,?,?,?,?,?)",
        &[
            json!("run-acp-1"),
            json!(conv),
            json!("default"),
            json!(1),
            json!("running"),
            json!(raxor_core::now_rfc3339()),
        ],
    )
    .await
    .unwrap();
    let upd = json!({"sessionUpdate": "usage_update", "used": 100,
                     "size": 1000, "cost": {"amount": 0.5, "currency": "USD"}});
    let inserted = raxor_server::bridge::record_usage_event(
        &state.pool,
        "run-acp-1",
        &conv,
        "session-1",
        &upd,
    )
    .await;
    assert_eq!(inserted, 1);
    // Replay of the latest triple folds to nothing (idempotent).
    let inserted = raxor_server::bridge::record_usage_event(
        &state.pool,
        "run-acp-1",
        &conv,
        "session-1",
        &upd,
    )
    .await;
    assert_eq!(inserted, 0);
    let upd2 = json!({"sessionUpdate": "usage_update", "used": 250,
                      "size": 1000, "cost": {"amount": 0.9, "currency": "USD"}});
    assert_eq!(
        raxor_server::bridge::record_usage_event(
            &state.pool,
            "run-acp-1",
            &conv,
            "session-1",
            &upd2,
        )
        .await,
        1
    );
    let (s, list) = call(
        &app,
        "GET",
        &format!("/api/v1/usage-records?conversation_id={conv}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{list}");
    assert_eq!(list["stats"]["snapshot_count"], json!(2));
    assert_eq!(list["stats"]["delta_request_count"], json!(0));
    // Occupancy is not input tokens; latest snapshot only.
    assert_eq!(list["stats"]["input_tokens"], Value::Null);
    assert_eq!(
        list["stats"]["latest_snapshot"]["context_used_tokens"],
        json!(250)
    );
    assert_eq!(list["items"][0]["semantics"], json!("snapshot"));
    assert_eq!(list["items"][0]["api"], json!("acp"));
    assert_eq!(list["items"][0]["provider_id"], json!("fake"));
}
