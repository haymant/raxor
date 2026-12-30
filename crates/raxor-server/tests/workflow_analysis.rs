//! RSI R2 static Petri analysis: analyze API, template analysis,
//! publish gate (errors block, warnings publish).
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use raxor_server::{build_state, config::Config, router, AppState};
use serde_json::{json, Value};
use tower::ServiceExt;

async fn setup(enabled: bool) -> (axum::Router, String, AppState) {
    let dir = std::env::temp_dir().join(format!("raxor-wf-analysis-{}", raxor_core::new_id()));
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
            {"key": "done", "is_end": true}
        ],
        "transitions": [
            {"key": "map", "handler_key": "builtin.map"}
        ],
        "arcs": [
            {"from": "start", "to": "map"},
            {"from": "map", "to": "done"}
        ]
    })
}

/// Structurally valid, statically deadlocked: join needs a+b, but
/// b is produced by consuming the only a token.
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

#[tokio::test]
async fn analyze_api_reports_findings() {
    let (app, token, _state) = setup(true).await;
    // Clean net.
    let (s, report) = call(
        &app,
        "POST",
        "/api/v1/workflow-templates/analyze",
        Some(&token),
        Some(json!({"definition": linear_def()})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{report}");
    assert_eq!(report["summary"]["publishable"], json!(true), "{report}");
    assert_eq!(report["summary"]["completion_reachable"], json!(true));

    // Deadlock net: findings must name the stranded place for
    // diagram highlighting.
    let (s, report) = call(
        &app,
        "POST",
        "/api/v1/workflow-templates/analyze",
        Some(&token),
        Some(json!({"definition": deadlock_def()})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{report}");
    assert_eq!(report["summary"]["publishable"], json!(false), "{report}");
    let codes: Vec<&str> = report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f["code"].as_str())
        .collect();
    assert!(
        codes.contains(&"deadlock") || codes.contains(&"no_path_to_end"),
        "{codes:?}"
    );
    assert!(
        report["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["places"]
                .as_array()
                .map(|ps| ps.iter().any(|p| p == "b"))
                .unwrap_or(false)),
        "{report}"
    );
}

#[tokio::test]
async fn publish_gate_blocks_errors_allows_warnings() {
    let (app, token, _state) = setup(true).await;
    // Error findings block publish with 422 + findings in message.
    let (s, body) = call(
        &app,
        "POST",
        "/api/v1/workflow-templates",
        Some(&token),
        Some(json!({"name": "dead", "definition": deadlock_def(),
                    "publish": true})),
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

    // Draft (no publish) still saves.
    let (s, tpl) = call(
        &app,
        "POST",
        "/api/v1/workflow-templates",
        Some(&token),
        Some(json!({"name": "dead-draft", "definition": deadlock_def(),
                    "publish": false})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{tpl}");
    let tpl_id = tpl["id"].as_str().unwrap().to_string();
    let rev_id = tpl["revision"]["id"].as_str().unwrap().to_string();

    // Publishing the draft revision is gated too.
    let (s, body) = call(
        &app,
        "POST",
        &format!("/api/v1/workflow-templates/{tpl_id}/revisions/{rev_id}/publish"),
        Some(&token),
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body}");

    // Template analysis endpoint analyzes the draft revision.
    let (s, report) = call(
        &app,
        "GET",
        &format!("/api/v1/workflow-templates/{tpl_id}/analysis"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{report}");
    assert_eq!(report["summary"]["publishable"], json!(false), "{report}");
    assert_eq!(report["revision_status"], json!("draft"));

    // Clean net publishes and carries the analysis report.
    let (s, tpl) = call(
        &app,
        "POST",
        "/api/v1/workflow-templates",
        Some(&token),
        Some(json!({"name": "clean", "definition": linear_def(),
                    "publish": true})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{tpl}");
    assert_eq!(
        tpl["analysis"]["summary"]["publishable"],
        json!(true),
        "{tpl}"
    );
}
