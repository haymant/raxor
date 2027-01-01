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
        sandbox: Default::default(),
        serverless: false,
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

/// Petri projection stamped on the provider run: `runs.workflow_id`
/// set, projection rows exist, main token at `place`, and every
/// recorded run event carries the workflow id (the Workflow dialog
/// filters runs to workflow_id, so this is what populates it).
async fn assert_projection(state: &AppState, run_id: &str, place: &str) {
    let runs = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT workflow_id FROM runs WHERE id = ?",
        &[json!(run_id)],
    )
    .await
    .unwrap();
    let workflow_id = runs[0]["workflow_id"]
        .as_str()
        .unwrap_or_else(|| panic!("run {run_id} has no workflow_id: {runs:?}"))
        .to_string();
    let projections = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT id FROM workflows WHERE id = ? AND run_id = ?",
        &[json!(workflow_id), json!(run_id)],
    )
    .await
    .unwrap();
    assert_eq!(projections.len(), 1, "projection row for {run_id}");
    let tokens = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT p.place_key AS place_key FROM workflow_tokens t \
         JOIN workflow_places p ON p.id = t.place_id WHERE t.run_id = ?",
        &[json!(run_id)],
    )
    .await
    .unwrap();
    assert_eq!(tokens.len(), 1, "main token for {run_id}: {tokens:?}");
    assert_eq!(tokens[0]["place_key"], json!(place), "token place {run_id}");
    let events = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT workflow_id, kind FROM workflow_events WHERE run_id = ? ORDER BY sequence",
        &[json!(run_id)],
    )
    .await
    .unwrap();
    assert!(!events.is_empty(), "events recorded for {run_id}");
    assert!(
        events
            .iter()
            .all(|e| e["workflow_id"] == json!(workflow_id)),
        "all events carry workflow_id for {run_id}: {events:?}"
    );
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
    // Petri projection stamped (dialog populates for /r runs).
    assert_projection(&state, "run-slash-1", "done").await;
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
    // Slash-error runs still get a Petri projection (token failed),
    // so the Workflow dialog shows the failed run.
    assert_projection(&state, "run-slash-err-1", "failed").await;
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

#[tokio::test]
async fn slash_prefers_owner_copy_over_system_template() {
    let (app, token, state, _dir) = setup().await;
    // Publishing an edited copy of the seeded system template
    // (same name) must shadow it, not make /r ambiguous.
    let tpl = create_template(&app, &token, "Latest file · first row", true).await;
    let conv = conversation(&app, &token, None).await;
    let raw = send(
        &app,
        &token,
        &conv,
        "run-slash-owner-copy",
        "default",
        None,
        "/r[Latest file · first row](count=1) hello owner copy",
    )
    .await;
    assert!(!raw.contains("is ambiguous"), "{raw}");
    assert!(raw.contains("hello owner copy"), "{raw}");
    assert!(raw.contains("RUN_FINISHED"), "{raw}");
    // The launched workflow run is the owner's template, not system.
    let runs = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT workflow_template_id FROM workflow_runs \
         WHERE id = (SELECT workflow_run_id FROM runs WHERE id = 'run-slash-owner-copy')",
        &[],
    )
    .await
    .unwrap();
    assert_eq!(runs[0]["workflow_template_id"], tpl["id"]);
    assert_projection(&state, "run-slash-owner-copy", "done").await;

    // Archiving the owner copy un-shadows the system template:
    // /r resolves again (and now fails on the system template's
    // own params, proving which tier was picked).
    let (s, patched) = call(
        &app,
        "PATCH",
        &format!("/api/v1/workflow-templates/{}", tpl["id"].as_str().unwrap()),
        &token,
        Some(json!({"archived": true})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{patched}");
    let raw = send(
        &app,
        &token,
        &conv,
        "run-slash-unshadowed",
        "default",
        None,
        "/r[Latest file · first row](count=1) hello again",
    )
    .await;
    assert!(raw.contains("Unknown parameter `count`"), "{raw}");
    assert!(!raw.contains("is ambiguous"), "{raw}");
}

#[tokio::test]
async fn workflow_profile_run_gets_petri_projection() {
    let (app, token, state, _dir) = setup().await;
    // Prompt-only template so a bare chat prompt launches it.
    let def = json!({
        "schema_version": "raxor.workflow-template.v1",
        "params": [{"name": "prompt", "type": "string", "required": true}],
        "places": [{"key": "start", "is_start": true}, {"key": "done", "is_end": true}],
        "transitions": [{"key": "map", "handler_key": "builtin.map",
            "output_mappings": [{"to": "/echo", "from": "/params/prompt"}]}],
        "arcs": [{"from": "start", "to": "map"}, {"from": "map", "to": "done"}]
    });
    let (s, tpl) = call(
        &app,
        "POST",
        "/api/v1/workflow-templates",
        &token,
        Some(json!({"name": "EchoProfile", "definition": def, "publish": true})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{tpl}");
    let (s, profile) = call(
        &app,
        "POST",
        "/api/v1/profiles",
        &token,
        Some(json!({
            "id": "echo-wf-profile", "name": "Echo workflow profile",
            "executor_kind": "workflow",
            "workflow_template_id": tpl["id"],
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{profile}");
    let conv = conversation(&app, &token, None).await;
    let raw = send(
        &app,
        &token,
        &conv,
        "run-wf-profile-1",
        "echo-wf-profile",
        None,
        "hello profile",
    )
    .await;
    assert!(raw.contains("hello profile"), "{raw}");
    assert!(raw.contains("RUN_FINISHED"), "{raw}");
    assert!(!raw.contains("RUN_ERROR"), "{raw}");
    // Petri projection stamped (dialog populates for
    // workflow-profile conversations).
    assert_projection(&state, "run-wf-profile-1", "done").await;
}

#[tokio::test]
async fn slash_infers_media_params_over_defaults() {
    // nip-video-maker shape: well-known params with defaults; the
    // prompt infers overrides, explicit params beat inference, and
    // provenance lands in param_sources.
    let (app, token, _state, _dir) = setup().await;
    let def = json!({
        "schema_version": "raxor.workflow-template.v1",
        "params": [
            {"name": "prompt", "type": "string", "default": ""},
            {"name": "topics", "type": "array", "default": ["investment"]},
            {"name": "sectors", "type": "array", "default": []},
            {"name": "period", "type": "string", "default": "1 week"},
            {"name": "period_days", "type": "integer", "default": 7},
            {"name": "source_types", "type": "array", "default": ["podcast"]},
            {"name": "length_minutes", "type": "number", "default": 7},
            {"name": "length_min_minutes", "type": "number", "default": 5},
            {"name": "length_max_minutes", "type": "number", "default": 10},
            {"name": "audience", "type": "string", "default": "youtube-wechat"},
            {"name": "tone", "type": "string", "default": "cairn/professional"},
            {"name": "publish", "type": "boolean", "default": false},
            {"name": "topic_filter", "type": "boolean", "default": false},
            {"name": "resolved_params", "type": "object", "default": {}},
            {"name": "param_sources", "type": "object", "default": {}}
        ],
        "places": [
            {"key": "start", "is_start": true},
            {"key": "done", "is_end": true}
        ],
        "transitions": [
            {"key": "map", "handler_key": "builtin.map",
             "output_mappings": [
                {"to": "/topics", "from": "/params/topics"},
                {"to": "/period_days", "from": "/params/period_days"}
             ]}
        ],
        "arcs": [
            {"from": "start", "to": "map"},
            {"from": "map", "to": "done"}
        ]
    });
    let (s, tpl) = call(
        &app,
        "POST",
        "/api/v1/workflow-templates",
        &token,
        Some(json!({"name": "nip-video-maker", "definition": def,
                    "publish": true})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{tpl}");
    let conv = conversation(&app, &token, None).await;
    let raw = send(
        &app,
        &token,
        &conv,
        "run-slash-nip",
        "default",
        None,
        "/r[nip-video-maker] AI advance past 2 days YouTube and news, 7 minutes",
    )
    .await;
    assert!(raw.contains("RUN_FINISHED"), "{raw}");
    assert!(!raw.contains("RUN_ERROR"), "{raw}");
    let runs = raxor_server::db::fetch_all(
        &_state.pool,
        "SELECT workflow_run_id FROM runs WHERE id = 'run-slash-nip'",
        &[],
    )
    .await
    .unwrap();
    let wf = runs[0]["workflow_run_id"].as_str().unwrap().to_string();
    let (s, run) = call(
        &app,
        "GET",
        &format!("/api/v1/workflow-runs/{wf}"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{run}");
    assert_eq!(run["params"]["topics"], json!(["AI advance"]));
    assert_eq!(run["params"]["period"], json!("2 days"));
    assert_eq!(run["params"]["period_days"], json!(2));
    assert_eq!(run["params"]["source_types"], json!(["youtube", "news"]));
    assert_eq!(run["params"]["length_minutes"], json!(7));
    assert_eq!(run["params"]["audience"], json!("youtube-wechat"));
    assert_eq!(run["params"]["publish"], json!(false));
    assert_eq!(run["params"]["param_sources"]["topics"], json!("inferred"));
    assert_eq!(run["params"]["param_sources"]["audience"], json!("default"));
}
