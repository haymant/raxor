use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use raxor_server::{build_state, config::Config, router};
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

async fn setup() -> (axum::Router, String, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("raxor-w2-{}", raxor_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = Config {
        database_url: format!("sqlite://{}/test.db", dir.display()),
        lake_dir: dir.join("lake"),
        admin_api_key: None,
        bootstrap_keys_env: None,
        public_origin: None,
        bind: "127.0.0.1:0".into(),
        fake_agent_bin: fake_bin(),
        acp_tunnel_token: None,
        remote_acp_url: None,
        max_artifact_bytes: 1024 * 1024,
    };
    let state = build_state(cfg).await.unwrap();
    let token = std::fs::read_to_string(dir.join("lake/bootstrap-api-key.txt"))
        .unwrap()
        .trim()
        .to_string();
    (router(state), token, dir)
}

async fn post(app: &axum::Router, uri: &str, token: &str, body: Value) -> (StatusCode, String) {
    let req = Request::builder()
        .method("POST")
        .uri(uri)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .header("accept", "text/event-stream")
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 22)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

fn events(sse: &str) -> Vec<Value> {
    sse.lines()
        .filter_map(|l| l.strip_prefix("data:"))
        .filter_map(|d| serde_json::from_str(d.trim()).ok())
        .collect()
}

#[tokio::test]
async fn ag_ui_text_and_tool_stream() {
    let (app, token, dir) = setup().await;
    let (s, body) = post(
        &app,
        "/ag-ui",
        &token,
        json!({
            "threadId": "conv-1", "runId": "run-1",
            "messages": [{"id": "m1", "role": "user", "content": "hi tool"}],
            "tools": [], "context": [], "forwardedProps": {}
        }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let ev = events(&body);
    let types: Vec<&str> = ev.iter().filter_map(|e| e["type"].as_str()).collect();
    assert_eq!(types.first(), Some(&"RUN_STARTED"), "{types:?}");
    assert!(types.contains(&"STATE_SNAPSHOT"));
    assert!(types.contains(&"TEXT_MESSAGE_CONTENT"));
    assert!(types.contains(&"TOOL_CALL_START"));
    assert!(types.contains(&"TOOL_CALL_RESULT"));
    assert_eq!(types.last(), Some(&"RUN_FINISHED"));
    let text: String = ev
        .iter()
        .filter(|e| e["type"] == "TEXT_MESSAGE_CONTENT")
        .filter_map(|e| e["delta"].as_str())
        .collect();
    assert!(text.contains("Hello from fake ACP agent"), "{text}");

    // Replay from cursor: only events after seq 2.
    let (s, body) = post(
        &app,
        "/ag-ui",
        &token,
        json!({
            "threadId": "conv-1", "runId": "run-1", "messages": [],
            "forwardedProps": {"eventCursor": "seq:2"}
        }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let ev = events(&body);
    assert!(!ev.is_empty());
    assert_ne!(ev[0]["type"], "RUN_STARTED");
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn permission_interrupt_resume_and_grant() {
    let (app, token, dir) = setup().await;
    let (s, body) = post(
        &app,
        "/ag-ui",
        &token,
        json!({
            "threadId": "conv-2", "runId": "run-2",
            "messages": [{"id": "m1", "role": "user", "content": "please permission"}],
            "forwardedProps": {}
        }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let ev = events(&body);
    let interrupt = ev.iter().find(|e| e["type"] == "RUN_FINISHED").unwrap();
    assert_eq!(interrupt["outcome"]["type"], "interrupt", "{ev:?}");
    let approval_id = interrupt["outcome"]["interrupts"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Resume before decision -> 409.
    let (s, _) = post(
        &app,
        "/ag-ui",
        &token,
        json!({
            "threadId": "conv-2", "runId": "run-2b", "messages": [],
            "resume": [{"interruptId": approval_id, "status": "resolved",
                        "payload": {"approvalId": approval_id, "decision": "always_allow"}}]
        }),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);

    // REST decision (authoritative), then resume.
    let (s, _) = post(
        &app,
        &format!("/api/v1/approvals/{approval_id}/decision"),
        &token,
        json!({"decision": "always_allow"}),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (s, body) = post(
        &app,
        "/ag-ui",
        &token,
        json!({
            "threadId": "conv-2", "runId": "run-3", "messages": [],
            "resume": [{"interruptId": approval_id, "status": "resolved",
                        "payload": {"approvalId": approval_id, "decision": "always_allow"}}]
        }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let ev = events(&body);
    let text: String = ev
        .iter()
        .filter(|e| e["type"] == "TEXT_MESSAGE_CONTENT")
        .filter_map(|e| e["delta"].as_str())
        .collect();
    assert!(text.contains("Permission granted"), "{ev:?}");
    assert_eq!(ev.last().unwrap()["type"], "RUN_FINISHED");

    // Second permission prompt in same session auto-grants (Always Allow).
    let (s, body) = post(
        &app,
        "/ag-ui",
        &token,
        json!({
            "threadId": "conv-2", "runId": "run-4",
            "messages": [{"id": "m2", "role": "user", "content": "permission again"}],
            "forwardedProps": {}
        }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let ev = events(&body);
    assert!(
        ev.iter()
            .any(|e| e["name"] == "raxor.approval.auto_granted"),
        "{ev:?}"
    );
    assert_eq!(ev.last().unwrap()["outcome"]["type"], "success");
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn relative_lake_dir_yields_absolute_acp_cwd() {
    // Regression: Copilot rejects session/new with relative cwd
    // ("Directory path must be absolute: .raxor-lake").
    let rel = std::path::PathBuf::from(format!(".raxor-lake-test-{}", raxor_core::new_id()));
    let cfg = Config {
        database_url: format!("sqlite://{}/raxor.db", rel.display()),
        lake_dir: rel.clone(),
        admin_api_key: Some("test-admin".into()),
        bootstrap_keys_env: None,
        public_origin: None,
        bind: "127.0.0.1:0".into(),
        fake_agent_bin: fake_bin(),
        acp_tunnel_token: None,
        remote_acp_url: None,
        max_artifact_bytes: 1024 * 1024,
    };
    let state = build_state(cfg).await.unwrap();
    assert!(state.cfg.lake_dir.is_absolute(), "lake_dir must absolutize");
    let token = std::fs::read_to_string(state.cfg.lake_dir.join("bootstrap-api-key.txt"))
        .unwrap()
        .trim()
        .to_string();
    let app = router(state);
    let (status, body) = post(
        &app,
        "/ag-ui",
        &token,
        json!({
            "threadId": "conv-rel", "runId": "run-rel",
            "messages": [{"id": "m1", "role": "user", "content": "hi"}],
            "tools": [], "context": [], "state": {}, "forwardedProps": {}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body.contains("cwd: /"),
        "agent cwd must be absolute: {body}"
    );
    let _ = std::fs::remove_dir_all(&rel);
}

#[test]
fn agent_command_resolves_exe_dir_sibling() {
    use raxor_server::bridge::resolve_agent_command_in;
    let dir = std::env::temp_dir().join(format!("raxor-exe-{}", raxor_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("raxor-fake-agent"), b"x").unwrap();
    let exe = dir.join("raxor-server");
    assert_eq!(
        resolve_agent_command_in("raxor-fake-agent", Some(&exe)),
        dir.join("raxor-fake-agent").to_string_lossy()
    );
    assert_eq!(resolve_agent_command_in("copilot", Some(&exe)), "copilot");
    assert_eq!(
        resolve_agent_command_in("/abs/agent", Some(&exe)),
        "/abs/agent"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
