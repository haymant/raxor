//! WORKFLOW-ADR Wave R4: timing + resource telemetry (§11, §15.16-18).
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

fn agent_def(instruction: &str) -> Value {
    json!({
        "schema_version": "raxor.workflow-template.v1",
        "places": [{"key": "start", "is_start": true},
                   {"key": "done", "is_end": true}],
        "transitions": [{"key": "agent", "handler_key": "raxor.agent_task",
                         "args": {"instruction": instruction}}],
        "arcs": [{"from": "start", "to": "agent"},
                 {"from": "agent", "to": "done"}]
    })
}

async fn launch(
    app: &axum::Router,
    token: &str,
    conv: &str,
    template_id: &str,
    key: &str,
    params: Value,
) -> String {
    let (s, run) = call_headers(
        app,
        "POST",
        "/api/v1/workflow-runs",
        Some(token),
        Some(json!({
            "conversation_id": conv, "template_id": template_id, "params": params
        })),
        &[("idempotency-key", key)],
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{run}");
    run["workflow_run_id"].as_str().unwrap().to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn timing_delay_retry_and_resource_scopes() {
    let (app, token, _state) = setup(true).await;
    let conv = conversation(&app, &token).await;

    // Deterministic run with a scheduled delay: delay counts as
    // queue wait, execution is monotonic-measured, totals add up.
    let mut def = linear_def();
    def["transitions"][0]["delay_ms"] = json!(150);
    let tpl = publish_template(&app, &token, def).await;
    let run_id = launch(
        &app,
        &token,
        &conv,
        tpl["id"].as_str().unwrap(),
        "timing-1",
        json!({"name": "li"}),
    )
    .await;
    let done = wait_status(&app, &token, &run_id, &["completed"]).await;
    let exec = &done["transition_executions"][0];
    assert!(exec["queue_wait_ms"].as_i64().unwrap() >= 140, "{exec}");
    assert!(exec["execution_elapsed_ms"].as_i64().unwrap() >= 0);
    assert_eq!(exec["approval_wait_ms"], json!(0));
    assert_eq!(exec["retry_delay_ms"], json!(0));
    assert_eq!(
        exec["total_elapsed_ms"].as_i64().unwrap(),
        exec["queue_wait_ms"].as_i64().unwrap() + exec["execution_elapsed_ms"].as_i64().unwrap()
    );
    assert_eq!(exec["timing_provenance"], json!("server_measured"));
    assert_eq!(exec["timing_quality"], json!("measured"));
    assert!(exec["process_epoch"].is_string());
    let task = &done["tasks"][0];
    assert_eq!(task["total_elapsed_ms"], exec["total_elapsed_ms"]);
    // Run timing + overlap-aware rollup in the snapshot.
    assert!(done["timing"]["wall_ms"].as_i64().unwrap() >= 140);
    assert!(done["timing"]["queue_wait_ms"].as_i64().unwrap() >= 0);
    assert_eq!(done["timing"]["critical_path_estimated"], json!(true));
    assert!(done["timing"]["critical_path_ms"].is_number());
    assert_eq!(done["timing"]["unknown_intervals"], json!(0));
    assert!(
        done["timing"]["active_execution_ms"].as_i64().unwrap()
            <= done["timing"]["total_work_ms"].as_i64().unwrap()
    );
    // Resource scopes: server + host are environment, not task.
    let scopes = done["resources"]["scopes"].as_array().unwrap();
    let server = scopes
        .iter()
        .find(|s| s["scope"] == "server_process")
        .expect("server_process scope");
    assert_eq!(server["task_attributable"], json!(false));
    if cfg!(target_os = "linux") {
        assert!(server["peak_rss_bytes"].as_i64().unwrap() > 0);
    }
    let host = scopes
        .iter()
        .find(|s| s["scope"] == "host_system")
        .expect("host_system scope");
    assert_eq!(host["task_attributable"], json!(false));
    assert_eq!(host["peak_rss_bytes"], Value::Null);
    // GPU unknown, never zero.
    assert_eq!(done["resources"]["gpu"]["validity"], json!("unknown"));
    assert_eq!(done["resources"]["gpu"]["gpu_util_percent"], Value::Null);
    assert!(done["resources"]["raw_samples"].as_i64().unwrap() >= 4);

    // Retry: measured retry delay on the failed attempt.
    let retry_def = json!({
        "schema_version": "raxor.workflow-template.v1",
        "places": [{"key": "start", "is_start": true},
                   {"key": "done", "is_end": true}],
        "transitions": [{
            "key": "copy", "handler_key": "builtin.copy_artifact",
            "args": {"artifact_id": "missing-artifact"},
            "retry": {"max_attempts": 2, "backoff_ms": 80}
        }],
        "arcs": [{"from": "start", "to": "copy"},
                 {"from": "copy", "to": "done"}]
    });
    let tpl = publish_template(&app, &token, retry_def).await;
    let run_id = launch(
        &app,
        &token,
        &conv,
        tpl["id"].as_str().unwrap(),
        "timing-retry",
        json!({}),
    )
    .await;
    let failed = wait_status(&app, &token, &run_id, &["failed"]).await;
    let attempts = failed["transition_executions"].as_array().unwrap();
    assert_eq!(attempts.len(), 2, "{attempts:?}");
    assert!(
        attempts[0]["retry_delay_ms"].as_i64().unwrap() >= 70,
        "{attempts:?}"
    );
    assert!(failed["timing"]["retry_delay_ms"].as_i64().unwrap() >= 70);
    assert!(failed["timing"]["wall_ms"].as_i64().unwrap() >= 70);
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_task_child_pid_tree_sampled() {
    let (app, token, _state) = setup(true).await;
    let conv = conversation(&app, &token).await;
    let tpl = publish_template(&app, &token, agent_def("echo timing")).await;
    let run_id = launch(
        &app,
        &token,
        &conv,
        tpl["id"].as_str().unwrap(),
        "timing-agent",
        json!({}),
    )
    .await;
    let done = wait_status(&app, &token, &run_id, &["completed"]).await;
    let scopes = done["resources"]["scopes"].as_array().unwrap();
    if cfg!(any(target_os = "linux", target_os = "macos")) {
        let child = scopes
            .iter()
            .find(|s| s["scope"] == "child_pid_tree")
            .expect("child_pid_tree scope for local ACP subprocess");
        assert_eq!(child["task_attributable"], json!(true));
        assert!(child["peak_rss_bytes"].as_i64().unwrap() > 0, "{child}");
        // Child RSS is the agent's, distinct from the server's.
        let server = scopes
            .iter()
            .find(|s| s["scope"] == "server_process")
            .unwrap();
        assert_ne!(child["peak_rss_bytes"], server["peak_rss_bytes"]);
    }
    assert!(done["tasks"][0]["execution_elapsed_ms"].is_number());
}

#[tokio::test]
async fn resource_cap_rollup_compaction_and_preflight() {
    let (app, token, state) = setup(true).await;
    // 305 samples for one task: 300 raw, rest minute rollups.
    for i in 0..305u64 {
        let mut sample = raxor_execution::ResourceSample::unknown(
            raxor_execution::ResourceScope::ChildPidTree { root_pid: 42 },
            raxor_core::now_rfc3339(),
            "test",
        );
        sample.task_id = Some("cap-task".into());
        sample.workflow_run_id = Some("cap-run".into());
        sample.sampled_at_ms = Some(1_700_000_000_000 + i * 2000);
        sample.validity = raxor_execution::SampleValidity::Valid;
        sample.rss_bytes = Some(1000 + i);
        sample.cpu_time_ms = Some(i * 10);
        let outcome = raxor_server::telemetry::record_resource_sample(&state.pool, &sample, None)
            .await
            .unwrap();
        assert_eq!(outcome, if i < 300 { "raw" } else { "rollup" });
    }
    let raw = raxor_server::db::fetch_one(
        &state.pool,
        "SELECT COUNT(*) AS n FROM resource_samples WHERE task_id = ?",
        &[json!("cap-task")],
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(raw["n"], json!(300));
    let rollups = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT * FROM resource_rollups WHERE task_id = ? AND metric = 'rss_bytes'",
        &[json!("cap-task")],
    )
    .await
    .unwrap();
    assert!(!rollups.is_empty());
    let counted: i64 = rollups
        .iter()
        .map(|r| r["sample_count"].as_i64().unwrap())
        .sum();
    assert_eq!(counted, 5);
    // Compaction: minute -> hour -> final by retention.
    let now = 1_700_000_000_000u64 + 25 * 3_600_000;
    let compacted = raxor_server::telemetry::compact_resource_rollups(&state.pool, now)
        .await
        .unwrap();
    assert!(compacted > 0);
    let hours = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT * FROM resource_rollups WHERE task_id = ? AND bucket_kind = 'hour'",
        &[json!("cap-task")],
    )
    .await
    .unwrap();
    assert!(!hours.is_empty());

    // Monitor endpoint: server scope real, GPU unknown.
    let (s, sample) = call(
        &app,
        "GET",
        "/api/v1/resource-monitor?scope=server_process",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{sample}");
    if cfg!(target_os = "linux") {
        assert!(sample["rss_bytes"].as_i64().unwrap() > 0);
    }
    assert_eq!(sample["gpu_util_percent"], Value::Null);

    // Local-model preflight: unknown VRAM claims no fit; measured
    // inputs fit/fallback per RIGA margin semantics.
    let (s, pre) = call(
        &app,
        "POST",
        "/api/v1/local-model/preflight",
        Some(&token),
        Some(json!({
            "model_name": "qwen3-4b", "model_bytes": 2500000000u64,
            "total_layers": 36, "kv_bytes_per_token": 100000,
            "trained_context": 32768
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{pre}");
    assert!(
        pre["fit"] == "unknown_require_decision" || pre["fit"] == "cpu_fallback",
        "{pre}"
    );
    assert_eq!(pre["claims_per_task_gpu_use"], json!(false));
    let (s, pre) = call(
        &app,
        "POST",
        "/api/v1/local-model/preflight",
        Some(&token),
        Some(json!({
            "model_name": "qwen3-4b", "model_bytes": 2500000000u64,
            "total_layers": 36, "kv_bytes_per_token": 100000,
            "trained_context": 32768,
            "free_vram_bytes": 16000000000u64,
            "free_ram_bytes": 16000000000u64
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{pre}");
    assert_eq!(pre["fit"], json!("gpu_full"));
    assert_eq!(pre["gpu_layers"], json!(36));
}

#[tokio::test(flavor = "multi_thread")]
async fn approval_wait_measured_separately_from_active() {
    let (app, token, _state) = setup(true).await;
    let conv = conversation(&app, &token).await;
    let tpl = publish_template(&app, &token, agent_def("permission please")).await;
    let run_id = launch(
        &app,
        &token,
        &conv,
        tpl["id"].as_str().unwrap(),
        "timing-gate",
        json!({}),
    )
    .await;
    // Wait for the pending gate, hold it, then approve.
    let mut approval_id = String::new();
    for _ in 0..400 {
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
            .and_then(|g| g.iter().find(|g| g["kind"] == "approval"))
        {
            approval_id = gate["id"].as_str().unwrap().to_string();
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(!approval_id.is_empty(), "approval gate never appeared");
    tokio::time::sleep(std::time::Duration::from_millis(180)).await;
    let (s, decision) = call(
        &app,
        "POST",
        &format!("/api/v1/approvals/{approval_id}/decision"),
        Some(&token),
        Some(json!({"decision": "allow_once"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{decision}");
    let done = wait_status(&app, &token, &run_id, &["completed"]).await;
    let exec = &done["transition_executions"][0];
    assert!(
        exec["approval_wait_ms"].as_i64().unwrap() >= 150,
        "{exec}"
    );
    assert!(
        exec["active_execution_ms"].as_i64().unwrap()
            <= exec["execution_elapsed_ms"].as_i64().unwrap() - 100,
        "{exec}"
    );
    assert!(done["timing"]["approval_wait_ms"].as_i64().unwrap() >= 150);
}
