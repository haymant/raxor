//! Wave R6: workflow template/run export + import (redacted, idempotent, no effect replay).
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
async fn export_import_roundtrip_redacted_and_idempotent() {
    let (app, token, _state) = setup(true).await;
    let conv = conversation(&app, &token).await;
    let mut def = resource_def(json!({"memory_request_bytes": 10_000_000u64}), None);
    // Template validation rejects plaintext secrets outright;
    // secret_ref references are the only allowed form.
    def["transitions"][0]["args"] = json!({"set": {"ok": true}, "secret_ref": "vault:demo"});
    def["params"] = json!([{"name": "api_key", "type": "string",
                            "required": false}]);
    let tpl = publish_template(&app, &token, def).await;
    let template_id = tpl["id"].as_str().unwrap().to_string();

    let (s, tpl_export) = call(
        &app,
        "GET",
        &format!("/api/v1/workflow-templates/{template_id}/export"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{tpl_export}");
    assert_eq!(
        tpl_export["schema"],
        json!("raxor.workflow-template-export/v1")
    );
    let text = tpl_export.to_string();
    assert!(text.contains("vault:demo"), "secret_ref kept: {text}");
    let (s, imported_tpl) = call(
        &app,
        "POST",
        "/api/v1/workflow-templates/import",
        Some(&token),
        Some(json!({"export": tpl_export})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{imported_tpl}");
    assert_ne!(imported_tpl["id"], json!(template_id));

    let (s, run) = launch_body(
        &app,
        &token,
        &conv,
        &template_id,
        "exp-1",
        json!({"params": {"api_key": "plaintext-should-redact"}}),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{run}");
    let run_id = run["workflow_run_id"].as_str().unwrap().to_string();
    let done = wait_status(&app, &token, &run_id, &["completed"]).await;

    let (s, export) = call(
        &app,
        "GET",
        &format!("/api/v1/workflow-runs/{run_id}/export"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{export}");
    assert_eq!(export["schema"], json!("raxor.workflow-run-export/v1"));
    assert!(!export.to_string().contains("plaintext-should-redact"));
    assert!(export["run"]["events"].as_array().unwrap().len() > 2);
    assert!(!export["run"]["admission_decisions"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(!export["run"]["resource_samples"]
        .as_array()
        .unwrap()
        .is_empty());

    let conv2 = conversation(&app, &token).await;
    let (s, imported) = call(
        &app,
        "POST",
        "/api/v1/workflow-runs/import",
        Some(&token),
        Some(json!({"export": export, "conversation_id": conv2})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{imported}");
    assert_eq!(imported["status"], json!("completed"));
    assert_eq!(imported["import_outcome"], json!("imported"));
    assert_ne!(imported["workflow_run_id"], json!(run_id));
    assert_eq!(
        imported["transition_executions"].as_array().unwrap().len(),
        done["transition_executions"].as_array().unwrap().len()
    );
    assert!(!imported["admission_decisions"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(!imported["resource_samples"].as_array().unwrap().is_empty());

    let (s, dup) = call(
        &app,
        "POST",
        "/api/v1/workflow-runs/import",
        Some(&token),
        Some(json!({"export": export, "conversation_id": conv2})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{dup}");
    assert_eq!(dup["import_outcome"], json!("duplicate"));
    assert_eq!(dup["workflow_run_id"], imported["workflow_run_id"]);

    let mut tampered = export.clone();
    tampered["revision"]["definition"]["transitions"][0]["key"] = json!("evil");
    let (s, rejected) = call(
        &app,
        "POST",
        "/api/v1/workflow-runs/import",
        Some(&token),
        Some(json!({"export": tampered, "conversation_id": conv2})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{rejected}");

    let (off_app, off_token, _off_state) = setup(false).await;
    let (s, _) = call(
        &off_app,
        "GET",
        &format!("/api/v1/workflow-runs/{run_id}/export"),
        Some(&off_token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

/// Structurally valid, statically deadlocked (same shape as the
/// workflow_analysis publish-gate test): error findings.
fn deadlock_def() -> Value {
    json!({
        "schema_version": "raxor.workflow-template.v1",
        "params": [],
        "places": [
            {"key": "start", "is_start": true},
            {"key": "a"}, {"key": "b"},
            {"key": "done", "is_end": true}
        ],
        "transitions": [
            {"key": "make_a", "handler_key": "builtin.map"},
            {"key": "make_b", "handler_key": "builtin.map"},
            {"key": "join", "handler_key": "builtin.join"}
        ],
        "arcs": [
            {"from": "start", "to": "make_a"},
            {"from": "make_a", "to": "a"},
            {"from": "a", "to": "make_b"},
            {"from": "make_b", "to": "b"},
            {"from": "a", "to": "join"},
            {"from": "b", "to": "join"},
            {"from": "join", "to": "done"}
        ]
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn import_run_analysis_gate_blocks_deadlocked_template() {
    let (app, token, state) = setup(true).await;
    let conv = conversation(&app, &token).await;
    // A run export whose template definition has error findings:
    // import must not insert it as a published, /r-runnable
    // revision (the R2 gate applies to this publish path too).
    let export = json!({
        "schema": "raxor.workflow-run-export/v1",
        "exported_at": "2026-12-26T00:00:00Z",
        "template": {"id": "src-tpl", "name": "deadlocked-import",
                     "description": null},
        "revision": {"id": "src-rev", "revision": 1,
                     "definition": deadlock_def()},
        "run": {"status": "completed", "params": {}, "events": [],
                "tokens": [], "transition_executions": [], "tasks": []},
        "provenance": {"source_run_id": "src-run"},
    });
    let (s, body) = call(
        &app,
        "POST",
        "/api/v1/workflow-runs/import",
        Some(&token),
        Some(json!({"export": export, "conversation_id": conv})),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap_or("")
            .contains("static analysis failed"),
        "{body}"
    );
    // Findings ride in the error message (same shape as publish).
    assert!(
        body["error"].as_str().unwrap_or("").contains("deadlock")
            || body["error"]
                .as_str()
                .unwrap_or("")
                .contains("no_path_to_end"),
        "{body}"
    );
    // Nothing was inserted: no template, no revision, no run.
    for (table, cond) in [
        ("workflow_templates", "name = 'deadlocked-import'"),
        ("workflow_template_revisions", "status = 'published'"),
        ("workflow_runs", "1 = 1"),
    ] {
        let rows = raxor_server::db::fetch_all(
            &state.pool,
            &format!("SELECT COUNT(*) AS n FROM {table} WHERE {cond}"),
            &[],
        )
        .await
        .unwrap();
        // Seeded system template revision is published; exclude it.
        let n = rows[0]["n"].as_i64().unwrap();
        if table == "workflow_template_revisions" {
            assert_eq!(n, 1, "only the seeded system revision: {rows:?}");
        } else {
            assert_eq!(n, 0, "{table} must stay empty: {rows:?}");
        }
    }
    // template_only mode is gated the same way.
    let (s, body) = call(
        &app,
        "POST",
        "/api/v1/workflow-runs/import",
        Some(&token),
        Some(json!({"export": export, "conversation_id": conv,
                    "mode": "template_only"})),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
}
