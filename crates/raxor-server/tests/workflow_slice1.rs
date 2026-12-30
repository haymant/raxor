//! WORKFLOW-ADR Slice 1 acceptance (§15.1–7): deterministic launch,
//! typed validation before effects, §8.1 idempotency, no fabricated
//! ACP rows, atomic sequence/token state under concurrent workers,
//! feature-flag-off behavior, fake/deterministic handlers in CI.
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
async fn flag_off_404_projection_intact() {
    // §15.6 / §14.5
    let (app, token, _state) = setup(false).await;
    let (s, health) = call(&app, "GET", "/api/v1/health", None, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(health["workflows_enabled"], json!(false));
    for (method, uri) in [
        ("GET", "/api/v1/workflow-templates"),
        ("POST", "/api/v1/workflow-templates"),
        ("GET", "/api/v1/workflow-runs"),
        ("POST", "/api/v1/workflow-runs"),
        ("GET", "/api/v1/workflow-handlers"),
    ] {
        let (s, _) = call(&app, method, uri, Some(&token), Some(json!({}))).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{method} {uri}");
    }
    // Existing conversation + projection snapshot routes still exist.
    let conv = conversation(&app, &token).await;
    assert!(!conv.is_empty());
    let (s, _) = call(
        &app,
        "GET",
        "/api/v1/workflows/nonexistent/snapshot",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn deterministic_launch_pinned_no_acp_rows() {
    // §15.1 + §15.4 + §15.7 (no LLM, deterministic handlers only)
    let (app, token, state) = setup(true).await;
    let tpl = publish_template(&app, &token, linear_def()).await;
    let template_id = tpl["id"].as_str().unwrap().to_string();
    let hash = tpl["revision"]["content_hash"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(tpl["revision"]["status"], json!("published"));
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
        &[("idempotency-key", "launch-1")],
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{run}");
    assert_eq!(run["template_hash"], json!(hash));
    assert_eq!(run["template_revision"], json!(1));
    let run_id = run["workflow_run_id"].as_str().unwrap().to_string();
    let done = wait_status(&app, &token, &run_id, &["completed"]).await;
    assert_eq!(done["type"], json!("executable"));
    let end_token = done["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["place_key"] == "done" && t["state"] == "active")
        .expect("active token at end place");
    assert_eq!(end_token["payload_json"]["greeting"], json!("li"));
    assert_eq!(end_token["payload_json"]["kind"], json!("demo"));
    assert_eq!(done["transition_executions"].as_array().unwrap().len(), 2);
    assert_eq!(done["tasks"].as_array().unwrap().len(), 2);

    // Publishing a newer revision does not move the pinned run.
    let mut def2 = linear_def();
    def2["params"][0]["description"] = json!("v2");
    let (s, rev2) = call(
        &app,
        "POST",
        &format!("/api/v1/workflow-templates/{template_id}/revisions"),
        Some(&token),
        Some(json!({"definition": def2, "publish": true})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{rev2}");
    assert_eq!(rev2["revision"], json!(2));
    let (_, after) = call(
        &app,
        "GET",
        &format!("/api/v1/workflow-runs/{run_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(after["template_hash"], json!(hash));
    assert_eq!(after["template_revision"], json!(1));

    // No fabricated ACP runs/sessions for a deterministic-only run.
    for table in ["runs", "acp_sessions"] {
        let rows = raxor_server::db::fetch_all(
            &state.pool,
            &format!("SELECT COUNT(*) AS n FROM {table}"),
            &[],
        )
        .await
        .unwrap();
        assert_eq!(rows[0]["n"], json!(0), "{table} must stay empty");
    }
}

#[tokio::test]
async fn idempotency_exact_section_8_1() {
    // §15.3
    let (app, token, _state) = setup(true).await;
    let tpl = publish_template(&app, &token, linear_def()).await;
    let template_id = tpl["id"].as_str().unwrap().to_string();
    let revision_id = tpl["revision"]["id"].as_str().unwrap().to_string();
    let conv = conversation(&app, &token).await;
    let body = json!({
        "conversation_id": conv, "template_id": template_id,
        "params": {"name": "li"}
    });
    // Missing key -> 400.
    let (s, _) = call(
        &app,
        "POST",
        "/api/v1/workflow-runs",
        Some(&token),
        Some(body.clone()),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, run) = call_headers(
        &app,
        "POST",
        "/api/v1/workflow-runs",
        Some(&token),
        Some(body.clone()),
        &[("idempotency-key", "k1")],
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{run}");
    let run_id = run["workflow_run_id"].clone();
    wait_status(&app, &token, run_id.as_str().unwrap(), &["completed"]).await;

    // Publish rev2, then replay the omitted-revision request: the
    // hash preserves omission, so this returns the original run
    // pinned to rev1 (200), not a new run on rev2.
    let mut def2 = linear_def();
    def2["params"][0]["description"] = json!("v2");
    let (s, _) = call(
        &app,
        "POST",
        &format!("/api/v1/workflow-templates/{template_id}/revisions"),
        Some(&token),
        Some(json!({"definition": def2, "publish": true})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    let (s, replay) = call_headers(
        &app,
        "POST",
        "/api/v1/workflow-runs",
        Some(&token),
        Some(body.clone()),
        &[("idempotency-key", "k1")],
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{replay}");
    assert_eq!(replay["workflow_run_id"], run_id);
    assert_eq!(replay["template_revision"], json!(1));

    // Same key, different params -> 409. Same key with the revision
    // now explicit is a different canonical request -> 409.
    let mut diff = body.clone();
    diff["params"]["name"] = json!("other");
    let (s, _) = call_headers(
        &app,
        "POST",
        "/api/v1/workflow-runs",
        Some(&token),
        Some(diff),
        &[("idempotency-key", "k1")],
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let mut explicit = body.clone();
    explicit["template_revision_id"] = json!(revision_id);
    let (s, _) = call_headers(
        &app,
        "POST",
        "/api/v1/workflow-runs",
        Some(&token),
        Some(explicit),
        &[("idempotency-key", "k1")],
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);

    // Unknown template/revision -> 404; unpublished revision -> 409.
    let (s, _) = call_headers(
        &app,
        "POST",
        "/api/v1/workflow-runs",
        Some(&token),
        Some(json!({"conversation_id": conv, "template_id": "nope",
                    "params": {"name": "x"}})),
        &[("idempotency-key", "k2")],
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = call_headers(
        &app,
        "POST",
        "/api/v1/workflow-runs",
        Some(&token),
        Some(json!({"conversation_id": conv, "template_id": template_id,
                    "template_revision_id": "nope", "params": {"name": "x"}})),
        &[("idempotency-key", "k3")],
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, draft) = call(
        &app,
        "POST",
        &format!("/api/v1/workflow-templates/{template_id}/revisions"),
        Some(&token),
        Some(json!({"definition": linear_def()})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{draft}");
    assert_eq!(draft["status"], json!("draft"));
    let (s, _) = call_headers(
        &app,
        "POST",
        "/api/v1/workflow-runs",
        Some(&token),
        Some(json!({"conversation_id": conv, "template_id": template_id,
                    "template_revision_id": draft["id"],
                    "params": {"name": "x"}})),
        &[("idempotency-key", "k4")],
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
}

#[tokio::test]
async fn invalid_inputs_fail_before_effects() {
    // §15.2: params, graph, handler version, permissions, secrets.
    let (app, token, state) = setup(true).await;
    // Non-bipartite arc.
    let mut bad = linear_def();
    bad["arcs"]
        .as_array_mut()
        .unwrap()
        .push(json!({"from": "start", "to": "checked"}));
    let (s, v) = call(
        &app,
        "POST",
        "/api/v1/workflow-templates",
        Some(&token),
        Some(json!({"name": "bad", "definition": bad, "publish": true})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    assert!(
        v["error"].as_str().unwrap().contains("non_bipartite_arc"),
        "{v}"
    );
    // Unknown handler version.
    let mut bad = linear_def();
    bad["transitions"][0]["handler_schema_version"] = json!(99);
    let (s, v) = call(
        &app,
        "POST",
        "/api/v1/workflow-templates",
        Some(&token),
        Some(json!({"name": "bad", "definition": bad, "publish": true})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    assert!(
        v["error"].as_str().unwrap().contains("unknown_handler"),
        "{v}"
    );
    // Plaintext secret in args.
    let mut bad = linear_def();
    bad["transitions"][0]["args"] = json!({"api_key": "sk-plaintext"});
    let (s, v) = call(
        &app,
        "POST",
        "/api/v1/workflow-templates",
        Some(&token),
        Some(json!({"name": "bad", "definition": bad, "publish": true})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    assert!(
        v["error"].as_str().unwrap().contains("secret_plaintext"),
        "{v}"
    );

    // Invalid params: 400 and no run row.
    let tpl = publish_template(&app, &token, linear_def()).await;
    let conv = conversation(&app, &token).await;
    let (s, v) = call_headers(
        &app,
        "POST",
        "/api/v1/workflow-runs",
        Some(&token),
        Some(json!({"conversation_id": conv,
                    "template_id": tpl["id"], "params": {"name": 42}})),
        &[("idempotency-key", "bad-params")],
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    let rows =
        raxor_server::db::fetch_all(&state.pool, "SELECT COUNT(*) AS n FROM workflow_runs", &[])
            .await
            .unwrap();
    assert_eq!(rows[0]["n"], json!(0));

    // Authoring needs approve scope; run-scope key cannot publish.
    let (s, key) = call(
        &app,
        "POST",
        "/api/v1/api-keys",
        Some(&token),
        Some(json!({"name": "runner", "scopes": ["read", "run"]})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{key}");
    let runner = key["token"].as_str().unwrap();
    let (s, _) = call(
        &app,
        "POST",
        "/api/v1/workflow-templates",
        Some(runner),
        Some(json!({"name": "x", "definition": linear_def(), "publish": true})),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // Per-owner, no sharing: another owner cannot see the template.
    let (s, key2) = call(
        &app,
        "POST",
        "/api/v1/api-keys",
        Some(&token),
        Some(json!({"name": "other", "scopes": ["read", "run", "approve"]})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    let other = key2["token"].as_str().unwrap();
    let (s, _) = call(
        &app,
        "GET",
        &format!("/api/v1/workflow-templates/{}", tpl["id"].as_str().unwrap()),
        Some(other),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn fanout_join_failure_retry_cancel_agent_stub() {
    let (app, token, _state) = setup(true).await;
    let conv = conversation(&app, &token).await;
    let launch = |app: axum::Router, token: String, conv: String, tpl: Value, key: &'static str| async move {
        let (s, run) = call_headers(
            &app,
            "POST",
            "/api/v1/workflow-runs",
            Some(&token),
            Some(json!({"conversation_id": conv, "template_id": tpl["id"],
                        "params": {}})),
            &[("idempotency-key", key)],
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{run}");
        run["workflow_run_id"].as_str().unwrap().to_string()
    };

    // Fan-out -> two branches -> builtin.join (all).
    let fanout = json!({
        "schema_version": "raxor.workflow-template.v1",
        "places": [
            {"key": "start", "is_start": true}, {"key": "a"}, {"key": "b"},
            {"key": "ja"}, {"key": "jb"}, {"key": "done", "is_end": true}
        ],
        "transitions": [
            {"key": "split", "handler_key": "builtin.map"},
            {"key": "ta", "handler_key": "builtin.map",
             "args": {"set": {"branch": "a"}}},
            {"key": "tb", "handler_key": "builtin.map",
             "args": {"set": {"branch": "b"}}},
            {"key": "join", "handler_key": "builtin.join",
             "join": {"kind": "all", "on_failure": "fail"}}
        ],
        "arcs": [
            {"from": "start", "to": "split"},
            {"from": "split", "to": "a"}, {"from": "split", "to": "b"},
            {"from": "a", "to": "ta"}, {"from": "ta", "to": "ja"},
            {"from": "b", "to": "tb"}, {"from": "tb", "to": "jb"},
            {"from": "ja", "to": "join"}, {"from": "jb", "to": "join"},
            {"from": "join", "to": "done"}
        ]
    });
    let tpl = publish_template(&app, &token, fanout).await;
    let run_id = launch(app.clone(), token.clone(), conv.clone(), tpl, "fanout").await;
    let done = wait_status(&app, &token, &run_id, &["completed"]).await;
    let end = done["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["place_key"] == "done" && t["state"] == "active")
        .unwrap();
    assert_eq!(end["payload_json"]["count"], json!(2), "{end}");

    // Any-join: one branch fails validation, other succeeds.
    let any_def = json!({
        "schema_version": "raxor.workflow-template.v1",
        "places": [
            {"key": "start", "is_start": true}, {"key": "a"}, {"key": "b"},
            {"key": "ja"}, {"key": "jb"}, {"key": "done", "is_end": true}
        ],
        "transitions": [
            {"key": "split", "handler_key": "builtin.map"},
            {"key": "ta", "handler_key": "builtin.validate",
             "args": {"equals": [{"path": "/tokens/a/x", "value": "nope"}]}},
            {"key": "tb", "handler_key": "builtin.map",
             "args": {"set": {"branch": "b"}}},
            {"key": "join", "handler_key": "builtin.join",
             "join": {"kind": "any", "cancel_remaining": true,
                      "on_all_failed": "fail"}}
        ],
        "arcs": [
            {"from": "start", "to": "split"},
            {"from": "split", "to": "a"}, {"from": "split", "to": "b"},
            {"from": "a", "to": "ta"}, {"from": "ta", "to": "ja"},
            {"from": "b", "to": "tb"}, {"from": "tb", "to": "jb"},
            {"from": "ja", "to": "join"}, {"from": "jb", "to": "join"},
            {"from": "join", "to": "done"}
        ]
    });
    let tpl = publish_template(&app, &token, any_def).await;
    let run_id = launch(app.clone(), token.clone(), conv.clone(), tpl, "any").await;
    let done = wait_status(&app, &token, &run_id, &["completed"]).await;
    let end = done["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["place_key"] == "done" && t["state"] == "active")
        .unwrap();
    assert_eq!(end["payload_json"]["count"], json!(1), "{end}");

    // Visible failure: validation mismatch fails the run.
    let fail_def = json!({
        "schema_version": "raxor.workflow-template.v1",
        "places": [{"key": "start", "is_start": true},
                   {"key": "done", "is_end": true}],
        "transitions": [
            {"key": "validate", "handler_key": "builtin.validate",
             "args": {"equals": [{"path": "/tokens/start/x", "value": 1}]}}
        ],
        "arcs": [{"from": "start", "to": "validate"},
                 {"from": "validate", "to": "done"}]
    });
    let tpl = publish_template(&app, &token, fail_def).await;
    let run_id = launch(app.clone(), token.clone(), conv.clone(), tpl, "fail").await;
    let failed = wait_status(&app, &token, &run_id, &["failed"]).await;
    assert!(failed["transition_executions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["status"] == "failed" && e["error_class"] == "validation"));

    // Bounded retry: copy_artifact of a missing artifact is
    // retryable; exactly max_attempts executions, then failed.
    let retry_def = json!({
        "schema_version": "raxor.workflow-template.v1",
        "places": [{"key": "start", "is_start": true},
                   {"key": "done", "is_end": true}],
        "transitions": [
            {"key": "copy", "handler_key": "builtin.copy_artifact",
             "args": {"artifact_id": "missing-artifact"},
             "retry": {"max_attempts": 3, "backoff_ms": 1}}
        ],
        "arcs": [{"from": "start", "to": "copy"},
                 {"from": "copy", "to": "done"}]
    });
    let tpl = publish_template(&app, &token, retry_def).await;
    let run_id = launch(app.clone(), token.clone(), conv.clone(), tpl, "retry").await;
    let failed = wait_status(&app, &token, &run_id, &["failed"]).await;
    let execs = failed["transition_executions"].as_array().unwrap();
    assert_eq!(execs.len(), 3, "{execs:?}");
    assert!(execs
        .iter()
        .all(|e| e["error_class"] == "artifact_not_found"));

    // Pilot: raxor.agent_task executes via the ACP executor.
    let (s, handlers) = call(&app, "GET", "/api/v1/workflow-handlers", Some(&token), None).await;
    assert_eq!(s, StatusCode::OK);
    assert!(handlers["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|h| h["handler_key"] == "raxor.agent_task"
            && h["effect_class"] == "external_non_idempotent"));
    let agent_def = json!({
        "schema_version": "raxor.workflow-template.v1",
        "places": [{"key": "start", "is_start": true},
                   {"key": "done", "is_end": true}],
        "transitions": [{"key": "agent", "handler_key": "raxor.agent_task"}],
        "arcs": [{"from": "start", "to": "agent"},
                 {"from": "agent", "to": "done"}]
    });
    let tpl = publish_template(&app, &token, agent_def).await;
    let run_id = launch(app.clone(), token.clone(), conv.clone(), tpl, "agent").await;
    let done = wait_status(&app, &token, &run_id, &["completed"]).await;
    assert!(done["transition_executions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["handler_key"] == "raxor.agent_task" && e["status"] == "completed"));
    assert_eq!(done["provider_runs"].as_array().unwrap().len(), 1);

    // Cancel during a bounded delay.
    let slow_def = json!({
        "schema_version": "raxor.workflow-template.v1",
        "places": [{"key": "start", "is_start": true},
                   {"key": "done", "is_end": true}],
        "transitions": [{"key": "slow", "handler_key": "builtin.map",
                         "delay_ms": 5000}],
        "arcs": [{"from": "start", "to": "slow"},
                 {"from": "slow", "to": "done"}]
    });
    let tpl = publish_template(&app, &token, slow_def).await;
    let run_id = launch(app.clone(), token.clone(), conv.clone(), tpl, "slow").await;
    let (s, cancelled) = call(
        &app,
        "POST",
        &format!("/api/v1/workflow-runs/{run_id}/cancel"),
        Some(&token),
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{cancelled}");
    let done = wait_status(&app, &token, &run_id, &["cancelled"]).await;
    assert_eq!(done["status"], json!("cancelled"));
}

#[tokio::test]
async fn events_sse_cursor_and_concurrent_workers() {
    // §15.5: sequence + materialized state atomic under concurrency.
    let (app, token, state) = setup(true).await;
    let conv = conversation(&app, &token).await;
    let mut def = linear_def();
    def["transitions"][0]["delay_ms"] = json!(300);
    let tpl = publish_template(&app, &token, def).await;
    let (s, run) = call_headers(
        &app,
        "POST",
        "/api/v1/workflow-runs",
        Some(&token),
        Some(json!({"conversation_id": conv, "template_id": tpl["id"],
                    "params": {"name": "li"}})),
        &[("idempotency-key", "conc")],
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{run}");
    let run_id = run["workflow_run_id"].as_str().unwrap().to_string();
    // Race two extra drivers against the spawned worker.
    let (a, b) = tokio::join!(
        raxor_server::workflows::drive_workflow_run(&state, &run_id),
        raxor_server::workflows::drive_workflow_run(&state, &run_id),
    );
    a.unwrap();
    b.unwrap();
    let done = wait_status(&app, &token, &run_id, &["completed"]).await;
    assert_eq!(done["transition_executions"].as_array().unwrap().len(), 2);

    let events = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT sequence, kind FROM workflow_events \
         WHERE workflow_run_id = ? ORDER BY sequence",
        &[json!(run_id)],
    )
    .await
    .unwrap();
    let sequences: Vec<i64> = events
        .iter()
        .map(|e| e["sequence"].as_i64().unwrap())
        .collect();
    assert_eq!(
        sequences,
        (1..=sequences.len() as i64).collect::<Vec<_>>(),
        "sequences must be contiguous from 1: {events:?}"
    );
    assert_eq!(events.first().unwrap()["kind"], json!("WorkflowRunCreated"));
    assert_eq!(
        events.last().unwrap()["kind"],
        json!("WorkflowRunCompleted")
    );

    // SSE after cursor: only later events; invalid cursor: snapshot.
    let (s, body) = call(
        &app,
        "GET",
        &format!("/api/v1/workflow-runs/{run_id}/events?after=2"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let raw = body["raw"].as_str().unwrap_or("");
    assert!(raw.contains("TransitionClaimed"), "{raw}");
    assert!(!raw.contains("WorkflowRunCreated"), "{raw}");
    let (s, body) = call(
        &app,
        "GET",
        &format!("/api/v1/workflow-runs/{run_id}/events?after=9999"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert!(
        body["raw"].as_str().unwrap_or("").contains("snapshot"),
        "{body}"
    );
}

#[tokio::test]
async fn normal_run_populates_effects_and_leases_ledger() {
    // ADR §12: a normal workflow run (no ops-API writes) records an
    // effect intent + lease per claimed transition, settled on
    // completion — the Effects & leases panel must not stay empty.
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
        &[("idempotency-key", "ledger-1")],
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{run}");
    let run_id = run["workflow_run_id"].as_str().unwrap().to_string();
    wait_status(&app, &token, &run_id, &["completed"]).await;

    let (s, effects) = call(
        &app,
        "GET",
        &format!("/api/v1/workflow-effects?run_id={run_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{effects}");
    let items = effects["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{effects}");
    for e in items {
        assert_eq!(e["status"], json!("succeeded"), "{e}");
        assert!(e["completed_at"].as_str().is_some(), "{e}");
        assert!(
            e["idempotency_key"]
                .as_str()
                .unwrap()
                .starts_with(&format!("{run_id}:")),
            "{e}"
        );
        assert_eq!(e["intent_json"]["effect_class"], json!("pure"), "{e}");
        assert!(
            e["intent_json"]["handler_key"]
                .as_str()
                .unwrap()
                .starts_with("builtin."),
            "{e}"
        );
    }
    let transitions: Vec<&str> = items
        .iter()
        .map(|e| e["transition_id"].as_str().unwrap())
        .collect();
    assert!(transitions.contains(&"validate") && transitions.contains(&"map"));

    let (s, leases) = call(&app, "GET", "/api/v1/workflow-leases", Some(&token), None).await;
    assert_eq!(s, StatusCode::OK, "{leases}");
    let items = leases["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{leases}");
    for l in items {
        assert_eq!(l["status"], json!("released"), "{l}");
        assert!(
            l["token_id"]
                .as_str()
                .unwrap()
                .starts_with(&format!("{run_id}:")),
            "{l}"
        );
        assert!(
            l["owner_id"].as_str().unwrap().starts_with("raxor-server:"),
            "{l}"
        );
        assert!(l["fencing_epoch"].as_i64().unwrap() >= 1, "{l}");
        assert!(l["lease_expires_at"].as_str().is_some(), "{l}");
    }
}
