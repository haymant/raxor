//! RSI R1 `/r` slash workflows: server-side interception in the
//! AG-UI bridge from any profile type, exact-name template
//! resolution, param coercion, free-text prompt binding, human
//! errors streamed into chat, and the `//r` escape. Parser unit
//! tests live in `slash_workflow.rs`.
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use raxor_server::{build_state, config::Config, router, AppState};
use serde_json::{json, Value};
use tower::ServiceExt;

async fn setup() -> (axum::Router, String, AppState, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("raxor-slash-{}", raxor_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = Config {
        database_url: format!(
            "sqlite://{}?mode=rwc",
            dir.join("raxor.db").to_string_lossy()
        ),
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
    (router(state.clone()), token, state, dir)
}

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"));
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

/// Send one prompt through /ag-ui; returns the raw SSE stream text.
async fn send(
    app: &axum::Router,
    token: &str,
    conv: &str,
    run_id: &str,
    profile_id: &str,
    workspace_id: Option<&str>,
    text: &str,
) -> String {
    let mut forwarded = json!({"conversationId": conv, "profileId": profile_id});
    if let Some(ws) = workspace_id {
        forwarded["workspaceId"] = json!(ws);
    }
    let (s, body) = call(
        app,
        "POST",
        "/ag-ui",
        token,
        Some(json!({
            "threadId": conv,
            "runId": run_id,
            "messages": [{
                "id": format!("{run_id}-user"), "role": "user",
                "content": text,
            }],
            "forwardedProps": forwarded,
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    body["raw"].as_str().unwrap_or("").to_string()
}

async fn conversation(app: &axum::Router, token: &str, workspace_id: Option<&str>) -> String {
    let mut body = json!({"title": "slash"});
    if let Some(ws) = workspace_id {
        body["primary_workspace_id"] = json!(ws);
    }
    let (s, conv) = call(app, "POST", "/api/v1/conversations", token, Some(body)).await;
    assert_eq!(s, StatusCode::CREATED, "{conv}");
    conv["id"].as_str().unwrap().to_string()
}

fn greet_def() -> Value {
    json!({
        "schema_version": "raxor.workflow-template.v1",
        "params": [
            {"name": "prompt", "type": "string", "required": true},
            {"name": "count", "type": "integer", "required": true}
        ],
        "places": [
            {"key": "start", "is_start": true},
            {"key": "checked"},
            {"key": "done", "is_end": true}
        ],
        "transitions": [
            {"key": "validate", "handler_key": "builtin.validate",
             "args": {"required_pointers": ["/params/prompt", "/params/count"]}},
            {"key": "map", "handler_key": "builtin.map",
             "output_mappings": [
                {"to": "/greeting", "from": "/params/prompt"},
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

async fn create_template(app: &axum::Router, token: &str, name: &str, publish: bool) -> Value {
    let (s, tpl) = call(
        app,
        "POST",
        "/api/v1/workflow-templates",
        token,
        Some(json!({"name": name, "definition": greet_def(), "publish": publish})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{tpl}");
    tpl
}

async fn workflow_run_count(state: &AppState) -> i64 {
    let rows =
        raxor_server::db::fetch_all(&state.pool, "SELECT COUNT(*) AS n FROM workflow_runs", &[])
            .await
            .unwrap();
    rows[0]["n"].as_i64().unwrap()
}

#[tokio::test]
async fn slash_runs_seeded_template_from_default_profile() {
    let (app, token, state, dir) = setup().await;
    let root = dir.join("ws");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("old.csv"), "old-header\n1\n").unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    std::fs::write(root.join("new.csv"), "new-header,cols\n2\n").unwrap();
    let (s, ws) = call(
        &app,
        "POST",
        "/api/v1/workspaces",
        &token,
        Some(json!({"name": "ws", "root_path": root.to_string_lossy()})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{ws}");
    let ws_id = ws["id"].as_str().unwrap().to_string();
    let conv = conversation(&app, &token, Some(&ws_id)).await;

    // Default (fake ACP) profile: /r intercepts before dispatch.
    let raw = send(
        &app,
        &token,
        &conv,
        "run-slash-1",
        "default",
        Some(&ws_id),
        "/r[Latest file · first row](recursive=false) show me the first row",
    )
    .await;
    assert!(raw.contains("RUN_STARTED"), "{raw}");
    assert!(raw.contains("raxor.workflow.run"), "{raw}");
    assert!(raw.contains("Latest file · first row"), "{raw}");
    assert!(raw.contains("TOOL_CALL_START"), "{raw}");
    assert!(raw.contains("new.csv"), "{raw}");
    assert!(raw.contains("new-header,cols"), "{raw}");
    assert!(raw.contains("RUN_FINISHED"), "{raw}");
    assert!(!raw.contains("RUN_ERROR"), "{raw}");

    // Persisted like a workflow-profile run; no ACP session.
    let rows = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT role, content_json FROM messages WHERE conversation_id = ? ORDER BY sequence",
        &[json!(conv)],
    )
    .await
    .unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(rows[0]["content_json"]["text"]
        .as_str()
        .unwrap()
        .starts_with("/r[Latest file"));
    assert!(rows[1]["content_json"]["text"]
        .as_str()
        .unwrap()
        .contains("new-header,cols"));
    let runs = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT status, workflow_run_id, profile_id FROM runs WHERE id = 'run-slash-1'",
        &[],
    )
    .await
    .unwrap();
    assert_eq!(runs[0]["status"], json!("completed"));
    assert_eq!(runs[0]["profile_id"], json!("default"));
    let wf_run_id = runs[0]["workflow_run_id"].as_str().unwrap().to_string();
    let sessions =
        raxor_server::db::fetch_all(&state.pool, "SELECT COUNT(*) AS n FROM acp_sessions", &[])
            .await
            .unwrap();
    assert_eq!(sessions[0]["n"], json!(0));
    // Free text recorded as run prompt provenance (no prompt param
    // declared by the seeded template).
    let (s, events) = call(
        &app,
        "GET",
        &format!("/api/v1/workflow-runs/{wf_run_id}"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{events}");
    assert_eq!(events["status"], json!("completed"));
    assert_eq!(events["params"]["recursive"], json!(false));
    assert_eq!(events["params"]["directory"], json!("."));
}

#[tokio::test]
async fn slash_free_text_binds_prompt_param() {
    let (app, token, _state, _dir) = setup().await;
    create_template(&app, &token, "Greet", true).await;
    let conv = conversation(&app, &token, None).await;
    let raw = send(
        &app,
        &token,
        &conv,
        "run-slash-greet",
        "default",
        None,
        "/r[Greet](count=2) hello world",
    )
    .await;
    assert!(raw.contains("RUN_FINISHED"), "{raw}");
    assert!(raw.contains("hello world"), "{raw}");
    assert!(!raw.contains("RUN_ERROR"), "{raw}");
    // Unbracketed convenience form resolves the same template.
    let raw = send(
        &app,
        &token,
        &conv,
        "run-slash-greet-2",
        "default",
        None,
        "/r Greet(count=1) hi again",
    )
    .await;
    assert!(raw.contains("hi again"), "{raw}");
    assert!(raw.contains("RUN_FINISHED"), "{raw}");
}

#[tokio::test]
async fn slash_errors_are_human_and_launch_nothing() {
    let (app, token, state, _dir) = setup().await;
    create_template(&app, &token, "Greet", true).await;
    create_template(&app, &token, "Drafty", false).await;
    create_template(&app, &token, "Dup", true).await;
    create_template(&app, &token, "Dup", true).await;
    let conv = conversation(&app, &token, None).await;
    let before = workflow_run_count(&state).await;

    let cases: Vec<(&str, &str)> = vec![
        ("/r", "Usage: /r[workflow name]"),
        ("/r[Nope] hi", "Unknown workflow"),
        (
            "/r[Latest file · first row](bogus=1)",
            "Unknown parameter `bogus`",
        ),
        (
            "/r[Latest file · first row](recursive=maybe)",
            "must be true or false",
        ),
        ("/r[Greet](count=two) hi", "must be an integer"),
        ("/r[Greet]()", "Missing required parameter `count`"),
        ("/r[Greet](count=1)", "Missing required parameter `prompt`"),
        ("/r[Drafty](count=1) hi", "no published revision"),
        ("/r[Dup](count=1) hi", "is ambiguous"),
        ("/r[Greet](count=1, count=2) hi", "given twice"),
    ];
    for (i, (text, want)) in cases.iter().enumerate() {
        let raw = send(
            &app,
            &token,
            &conv,
            &format!("run-slash-err-{i}"),
            "default",
            None,
            text,
        )
        .await;
        assert!(raw.contains("TEXT_MESSAGE_CONTENT"), "{text}: {raw}");
        assert!(raw.contains(want), "{text}: want {want:?} in {raw}");
        assert!(raw.contains("RUN_ERROR"), "{text}: {raw}");
        assert!(raw.contains("slash_workflow_error"), "{text}: {raw}");
    }
    // Unknown-workflow error lists the available names.
    let raw = send(
        &app,
        &token,
        &conv,
        "run-slash-err-names",
        "default",
        None,
        "/r[Nope] hi",
    )
    .await;
    assert!(raw.contains("Available workflows:"), "{raw}");
    assert!(raw.contains("Latest file · first row"), "{raw}");
    assert!(raw.contains("Greet"), "{raw}");

    assert_eq!(
        workflow_run_count(&state).await,
        before,
        "errors must never launch a workflow run"
    );
    // Errors persist as assistant messages (visible after reload).
    let rows = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT content_json FROM messages WHERE conversation_id = ? AND role = 'assistant'",
        &[json!(conv)],
    )
    .await
    .unwrap();
    assert_eq!(rows.len(), cases.len() + 1);
}

#[tokio::test]
async fn slash_escape_sends_literal_to_agent() {
    let (app, token, state, _dir) = setup().await;
    let conv = conversation(&app, &token, None).await;
    let before = workflow_run_count(&state).await;
    let raw = send(
        &app,
        &token,
        &conv,
        "run-slash-escape",
        "default",
        None,
        "//r[Latest file · first row] is just text",
    )
    .await;
    assert!(
        raw.contains("You said: /r[Latest file · first row] is just text"),
        "{raw}"
    );
    assert_eq!(workflow_run_count(&state).await, before);
}
