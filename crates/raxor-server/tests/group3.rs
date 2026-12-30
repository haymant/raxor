//! Group 3 (LI accepted WAVES defaults 2026-12-24): B8 citations,
//! C2 frontend tools, C3 generative UI producer contract.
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
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/debug/raxor-fake-agent");
    p.to_string_lossy().to_string()
}

async fn setup() -> (AppState, axum::Router, String, std::path::PathBuf) {
    setup_inner(None).await
}

/// C2 MCP subprocess proxies over real loopback HTTP, so that test
/// serves the router on an ephemeral port and points cfg.bind at it.
async fn setup_http() -> (AppState, axum::Router, String, std::path::PathBuf) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let (state, app, token, dir) = setup_inner(Some(addr)).await;
    let serve_app = app.clone();
    tokio::spawn(async move {
        let _ = axum::serve(listener, serve_app).await;
    });
    (state, app, token, dir)
}

async fn setup_inner(bind: Option<String>) -> (AppState, axum::Router, String, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("raxor-g3-{}", raxor_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = Config {
        database_url: format!("sqlite://{}", dir.join("raxor.db").display()),
        lake_dir: dir.join("lake"),
        admin_api_key: None,
        bootstrap_keys_env: None,
        public_origin: None,
        bind: bind.unwrap_or_else(|| "127.0.0.1:0".into()),
        fake_agent_bin: fake_bin(),
        acp_tunnel_token: None,
        remote_acp_url: None,
        max_artifact_bytes: 1024 * 1024,
        workflows_enabled: false,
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
    (state.clone(), router(state), token, dir)
}

async fn req(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, String) {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"));
    let body = match body {
        Some(v) => {
            b = b.header("content-type", "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let res = app.clone().oneshot(b.body(body).unwrap()).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 24)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

async fn run_ag_ui(app: &axum::Router, token: &str, input: Value) -> String {
    let (s, b) = req(app, "POST", "/ag-ui", token, Some(input)).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert!(b.contains("RUN_FINISHED"), "{b}");
    b
}

async fn messages(app: &axum::Router, token: &str, conv: &str) -> Vec<Value> {
    let (s, b) = req(
        app,
        "GET",
        &format!("/api/v1/messages?conversation_id={conv}"),
        token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let v: Value = serde_json::from_str(&b).unwrap();
    v["items"].as_array().cloned().unwrap_or_default()
}

#[tokio::test]
async fn b8_fake_sources_part_persisted_malformed_state_only() {
    let (_state, app, token, _dir) = setup().await;
    let conv = "conv-b8";
    let body = run_ag_ui(
        &app,
        &token,
        json!({"threadId": conv, "runId": "run-b8-1",
            "messages": [{"id": "m1", "role": "user",
                          "content": "sources sample please"}],
            "tools": [], "context": [], "forwardedProps": {}}),
    )
    .await;
    assert!(body.contains("raxor.sources"), "{body}");
    let rows = messages(&app, &token, conv).await;
    let part = rows
        .iter()
        .flat_map(|r| r["parts_json"].as_array().cloned().unwrap_or_default())
        .find(|p| p["name"] == "raxor.sources")
        .expect("persisted sources part");
    assert_eq!(part["data"]["sources"][0]["title"], "RAXOR protocol spec");
    // Malformed: no CUSTOM sources event, nothing persisted.
    let body = run_ag_ui(
        &app,
        &token,
        json!({"threadId": conv, "runId": "run-b8-2",
            "messages": [{"id": "m2", "role": "user",
                          "content": "malformed sources please"}],
            "tools": [], "context": [], "forwardedProps": {}}),
    )
    .await;
    assert!(
        !body.contains("\"type\":\"CUSTOM\",\"name\":\"raxor.sources\""),
        "{body}"
    );
    assert!(body.contains("STATE_DELTA"), "{body}");
    let rows = messages(&app, &token, conv).await;
    let count = rows
        .iter()
        .flat_map(|r| r["parts_json"].as_array().cloned().unwrap_or_default())
        .filter(|p| p["name"] == "raxor.sources")
        .count();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn c2_frontend_tool_mcp_loop_result_recorded() {
    // Real HTTP: the fake agent spawns the raxor-frontend MCP
    // server from session/new mcpServers and calls the host tool
    // through it mid-prompt; this test plays the browser host
    // (poll pending calls, post result) concurrently.
    let (_state, app, token, _dir) = setup_http().await;
    let conv = "conv-c2";
    let tools = json!([
        {"name": "get_host_value", "description": "Read host value",
         "parameters": {"type": "object", "properties": {}}},
        {"name": "set_host_value", "description": "Set host value",
         "parameters": {"type": "object",
             "properties": {"value": {"type": "string"}},
             "required": ["value"]}}]);
    let host_app = app.clone();
    let host_token = token.clone();
    let host = tokio::spawn(async move {
        for _ in 0..200 {
            let (s, b) = req(
                &host_app,
                "GET",
                &format!("/api/v1/conversations/{conv}/frontend-tool-calls"),
                &host_token,
                None,
            )
            .await;
            assert_eq!(s, StatusCode::OK, "{b}");
            let v: Value = serde_json::from_str(&b).unwrap();
            if let Some(call) = v["items"].as_array().and_then(|a| a.first()) {
                assert_eq!(call["name"], "get_host_value");
                let id = call["id"].as_str().unwrap().to_string();
                let (s, b) = req(
                    &host_app,
                    "POST",
                    &format!("/api/v1/frontend-tool-calls/{id}/result"),
                    &host_token,
                    Some(json!({"result": {"value": "host-value-42"}})),
                )
                .await;
                assert_eq!(s, StatusCode::OK, "{b}");
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("frontend tool call never queued");
    });
    let body = run_ag_ui(
        &app,
        &token,
        json!({"threadId": conv, "runId": "run-c2-1",
            "messages": [{"id": "m1", "role": "user",
                          "content": "please use the frontend get value"}],
            "tools": tools, "context": [], "forwardedProps": {}}),
    )
    .await;
    host.await.unwrap();
    assert!(body.contains("tc-frontend-1"), "{body}");
    assert!(body.contains("Frontend tool result received"), "{body}");
    assert!(body.contains("host-value-42"), "{body}");
    assert!(!body.contains("pendingToolCallIds"), "{body}");
    // Result recorded on the persisted tool-call part, one run only.
    let rows = messages(&app, &token, conv).await;
    let part = rows
        .iter()
        .flat_map(|r| r["parts_json"].as_array().cloned().unwrap_or_default())
        .find(|p| p["toolName"] == "get_host_value")
        .expect("persisted frontend tool part");
    assert_eq!(part["frontend"], true);
    assert!(part["result"].as_str().unwrap().contains("host-value-42"));
    let user_rows = rows.iter().filter(|r| r["role"] == "user").count();
    assert_eq!(user_rows, 1);
    // Malformed tool declaration is a 400, never silently dropped.
    let (s, b) = req(
        &app,
        "POST",
        "/ag-ui",
        &token,
        Some(json!({"threadId": conv, "runId": "run-c2-3",
            "messages": [{"id": "m3", "role": "user", "content": "hi"}],
            "tools": [{"name": "9bad"}], "context": [],
            "forwardedProps": {}})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{b}");
}

#[tokio::test]
async fn c3_fake_chart_persisted_invalid_kind_state_only() {
    let (_state, app, token, _dir) = setup().await;
    let conv = "conv-c3";
    let body = run_ag_ui(
        &app,
        &token,
        json!({"threadId": conv, "runId": "run-c3-1",
            "messages": [{"id": "m1", "role": "user",
                          "content": "chart sample please"}],
            "tools": [], "context": [], "forwardedProps": {}}),
    )
    .await;
    assert!(
        body.contains("\"type\":\"CUSTOM\",\"name\":\"raxor.generative\""),
        "{body}"
    );
    let rows = messages(&app, &token, conv).await;
    let part = rows
        .iter()
        .flat_map(|r| r["parts_json"].as_array().cloned().unwrap_or_default())
        .find(|p| p["name"] == "raxor.generative")
        .expect("persisted generative part");
    assert_eq!(part["data"]["kind"], "bar-chart");
    assert_eq!(part["data"]["series"][1]["value"], 7.0);
    // Unknown kind: state-only, no CUSTOM, nothing persisted.
    let body = run_ag_ui(
        &app,
        &token,
        json!({"threadId": conv, "runId": "run-c3-2",
            "messages": [{"id": "m2", "role": "user",
                          "content": "invalid chart please"}],
            "tools": [], "context": [], "forwardedProps": {}}),
    )
    .await;
    assert!(
        !body.contains("\"type\":\"CUSTOM\",\"name\":\"raxor.generative\""),
        "{body}"
    );
    let rows = messages(&app, &token, conv).await;
    let count = rows
        .iter()
        .flat_map(|r| r["parts_json"].as_array().cloned().unwrap_or_default())
        .filter(|p| p["name"] == "raxor.generative")
        .count();
    assert_eq!(count, 1);
}
