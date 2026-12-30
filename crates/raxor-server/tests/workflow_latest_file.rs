//! Seeded latest-file example + workflow profiles: deterministic
//! builtin.latest_file / builtin.read_first_line handlers bound to
//! the run workspace, profile executor fields (migration 0017),
//! POST /profiles/{id}/run-workflow, and the AG-UI bridge leg.
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use raxor_server::{build_state, config::Config, router, AppState};
use serde_json::{json, Value};
use tower::ServiceExt;

async fn setup() -> (axum::Router, String, AppState, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("raxor-wflf-{}", raxor_core::new_id()));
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
    call_headers(app, method, uri, token, body, &[]).await
}

async fn call_headers(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<Value>,
    headers: &[(&str, &str)],
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"));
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

async fn wait_run(app: &axum::Router, token: &str, run_id: &str, want: &[&str]) -> Value {
    for _ in 0..300 {
        let (s, run) = call(
            app,
            "GET",
            &format!("/api/v1/workflow-runs/{run_id}"),
            token,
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

fn end_payload(run: &Value) -> Value {
    run["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["place_key"] == "done" && t["state"] == "active")
        .expect("active token at done place")["payload_json"]
        .clone()
}

/// Workspace with old.csv < new.csv < sub/deep.csv by mtime.
async fn workspace_with_files(
    app: &axum::Router,
    token: &str,
    dir: &std::path::Path,
) -> (String, std::path::PathBuf) {
    let root = dir.join("ws");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("old.csv"), "old-header\n1\n").unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    std::fs::write(root.join("new.csv"), "new-header,cols\n2\n").unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    std::fs::write(root.join("sub/deep.csv"), "deep-header\n3\n").unwrap();
    let (s, ws) = call(
        app,
        "POST",
        "/api/v1/workspaces",
        token,
        Some(json!({"name": "ws", "root_path": root.to_string_lossy()})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{ws}");
    (ws["id"].as_str().unwrap().to_string(), root)
}

async fn conversation(app: &axum::Router, token: &str, workspace_id: Option<&str>) -> String {
    let mut body = json!({"title": "wf"});
    if let Some(ws) = workspace_id {
        body["primary_workspace_id"] = json!(ws);
    }
    let (s, conv) = call(app, "POST", "/api/v1/conversations", token, Some(body)).await;
    assert_eq!(s, StatusCode::CREATED, "{conv}");
    conv["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn seeded_example_and_profile_launch() {
    let (app, token, _state, dir) = setup().await;

    // Seed: profile + system template rev1 published + handlers.
    let (s, profile) = call(
        &app,
        "GET",
        "/api/v1/profiles/workflow-latest-file",
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{profile}");
    assert_eq!(profile["name"], json!("Workflow · Latest file first row"));
    assert_eq!(profile["executor_kind"], json!("workflow"));
    assert_eq!(
        profile["workflow_template_id"],
        json!("latest-file-first-row")
    );
    assert_eq!(profile["workflow_revision_policy"], json!("latest"));
    assert_eq!(profile["agent_id"], json!(""));

    let (s, tpl) = call(
        &app,
        "GET",
        "/api/v1/workflow-templates/latest-file-first-row",
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{tpl}");
    assert_eq!(tpl["owner_id"], json!("system"));
    assert_eq!(tpl["latest_published_revision"]["revision"], json!(1));
    assert_eq!(
        tpl["latest_published_revision"]["id"],
        json!("latest-file-first-row-rev1")
    );
    let def = &tpl["latest_published_revision"]["definition_json"];
    let keys: Vec<&str> = def["transitions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys, ["latest_file", "read_first_line"]);

    // System templates are launchable but not mutable by owners.
    let (s, _) = call(
        &app,
        "POST",
        "/api/v1/workflow-templates/latest-file-first-row/revisions",
        &token,
        Some(json!({"definition": def, "publish": true})),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    let (s, handlers) = call(&app, "GET", "/api/v1/workflow-handlers", &token, None).await;
    assert_eq!(s, StatusCode::OK);
    for key in ["builtin.latest_file", "builtin.read_first_line"] {
        let spec = handlers["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["handler_key"] == key)
            .unwrap_or_else(|| panic!("handler {key} registered"));
        assert_eq!(spec["effect_class"], json!("local_idempotent"), "{key}");
    }

    let (ws_id, _root) = workspace_with_files(&app, &token, &dir).await;
    // Workspace defaults from the conversation binding.
    let conv = conversation(&app, &token, Some(&ws_id)).await;
    let body = json!({
        "conversation_id": conv,
        "params": {},
        "prompt": "Show the first row of the latest file",
    });
    let (s, run) = call_headers(
        &app,
        "POST",
        "/api/v1/profiles/workflow-latest-file/run-workflow",
        &token,
        Some(body.clone()),
        &[("idempotency-key", "profile-launch-1")],
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{run}");
    assert_eq!(run["executor_kind"], json!("workflow"));
    assert_eq!(run["profile_id"], json!("workflow-latest-file"));
    assert_eq!(run["template_id"], json!("latest-file-first-row"));
    assert_eq!(run["template_revision"], json!(1));
    assert_eq!(run["workspace_id"], json!(ws_id));
    // Template declares no prompt param: stored, not mapped.
    assert_eq!(run["prompt_mapped_to_param"], json!(false));
    assert_eq!(
        run["prompt"],
        json!("Show the first row of the latest file")
    );
    let run_id = run["workflow_run_id"].as_str().unwrap().to_string();
    let done = wait_run(&app, &token, &run_id, &["completed"]).await;
    let payload = end_payload(&done);
    assert_eq!(payload["path"], json!("new.csv"), "{payload}");
    assert_eq!(payload["first_line"], json!("new-header,cols"));

    // Idempotent replay: same key + body -> 200, same run.
    let (s, replay) = call_headers(
        &app,
        "POST",
        "/api/v1/profiles/workflow-latest-file/run-workflow",
        &token,
        Some(body),
        &[("idempotency-key", "profile-launch-1")],
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{replay}");
    assert_eq!(replay["workflow_run_id"], json!(run_id));

    // Recursive finds the deeper, newer file.
    let (s, run) = call(
        &app,
        "POST",
        "/api/v1/profiles/workflow-latest-file/run-workflow",
        &token,
        Some(json!({
            "conversation_id": conv,
            "workspace_id": ws_id,
            "params": {"recursive": true},
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{run}");
    let done = wait_run(
        &app,
        &token,
        run["workflow_run_id"].as_str().unwrap(),
        &["completed"],
    )
    .await;
    let payload = end_payload(&done);
    assert_eq!(payload["path"], json!("sub/deep.csv"), "{payload}");
    assert_eq!(payload["first_line"], json!("deep-header"));

    // ACP profile cannot launch a workflow.
    let (s, v) = call(
        &app,
        "POST",
        "/api/v1/profiles/default/run-workflow",
        &token,
        Some(json!({"conversation_id": conv})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    assert!(v["error"]
        .as_str()
        .unwrap()
        .contains("not a workflow profile"));
}

#[tokio::test]
async fn profile_validation_roundtrip_and_prompt_param() {
    let (app, token, _state, dir) = setup().await;
    let (ws_id, _root) = workspace_with_files(&app, &token, &dir).await;
    let conv = conversation(&app, &token, Some(&ws_id)).await;

    for (body, needle) in [
        (
            json!({"name": "x", "executor_kind": "workflow"}),
            "workflow_template_id is required",
        ),
        (
            json!({"name": "x", "executor_kind": "workflow",
                   "workflow_template_id": "latest-file-first-row",
                   "workflow_revision_policy": "pinned"}),
            "workflow_template_revision_id is required",
        ),
        (
            json!({"name": "x", "executor_kind": "acp"}),
            "agent_id is required",
        ),
        (
            json!({"name": "x", "executor_kind": "bogus", "agent_id": "fake"}),
            "executor_kind must be acp|workflow",
        ),
        (
            json!({"name": "x", "executor_kind": "workflow",
                   "workflow_template_id": "latest-file-first-row",
                   "workflow_revision_policy": "bogus"}),
            "workflow_revision_policy must be latest|pinned",
        ),
    ] {
        let (s, v) = call(&app, "POST", "/api/v1/profiles", &token, Some(body)).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
        assert!(v["error"].as_str().unwrap().contains(needle), "{v}");
    }

    // Pinned workflow profile, agent_id omitted -> stored ''.
    let (s, profile) = call(
        &app,
        "POST",
        "/api/v1/profiles",
        &token,
        Some(json!({
            "id": "pinned-latest", "name": "Pinned latest",
            "executorKind": "workflow",
            "workflowTemplateId": "latest-file-first-row",
            "workflowRevisionPolicy": "pinned",
            "workflowTemplateRevisionId": "latest-file-first-row-rev1",
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{profile}");
    assert_eq!(profile["executor_kind"], json!("workflow"));
    assert_eq!(profile["agent_id"], json!(""));
    assert_eq!(
        profile["workflow_template_revision_id"],
        json!("latest-file-first-row-rev1")
    );

    // Patch = new revision, fields round-trip.
    let (s, patched) = call(
        &app,
        "PATCH",
        "/api/v1/profiles/pinned-latest",
        &token,
        Some(json!({"name": "Pinned latest v2", "workflow_revision_policy": "latest"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{patched}");
    assert_eq!(patched["revision"], json!(2));
    assert_eq!(patched["name"], json!("Pinned latest v2"));
    assert_eq!(patched["workflow_revision_policy"], json!("latest"));
    assert_eq!(patched["executor_kind"], json!("workflow"));

    // Switching to acp without an agent fails; with one succeeds.
    let (s, v) = call(
        &app,
        "PATCH",
        "/api/v1/profiles/pinned-latest",
        &token,
        Some(json!({"executor_kind": "acp"})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    let (s, patched) = call(
        &app,
        "PATCH",
        "/api/v1/profiles/pinned-latest",
        &token,
        Some(json!({"executor_kind": "acp", "agent_id": "fake"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{patched}");
    assert_eq!(patched["executor_kind"], json!("acp"));
    assert_eq!(patched["agent_id"], json!("fake"));

    // Template declaring a required prompt param: missing params
    // list the requirement; prompt text maps into params.prompt.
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
        Some(json!({"name": "echo", "definition": def, "publish": true})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{tpl}");
    let (s, profile) = call(
        &app,
        "POST",
        "/api/v1/profiles",
        &token,
        Some(json!({
            "id": "echo-wf", "name": "Echo workflow",
            "executor_kind": "workflow",
            "workflow_template_id": tpl["id"],
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{profile}");
    let (s, v) = call(
        &app,
        "POST",
        "/api/v1/profiles/echo-wf/run-workflow",
        &token,
        Some(json!({"conversation_id": conv, "params": {}})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    assert!(
        v["error"].as_str().unwrap().contains("param_required"),
        "{v}"
    );
    assert!(v["error"].as_str().unwrap().contains("prompt"), "{v}");

    let (s, run) = call(
        &app,
        "POST",
        "/api/v1/profiles/echo-wf/run-workflow",
        &token,
        Some(json!({"conversation_id": conv, "prompt": "hello workflow"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{run}");
    assert_eq!(run["prompt_mapped_to_param"], json!(true));
    assert_eq!(run["params"]["prompt"], json!("hello workflow"));
    let done = wait_run(
        &app,
        &token,
        run["workflow_run_id"].as_str().unwrap(),
        &["completed"],
    )
    .await;
    assert_eq!(end_payload(&done)["echo"], json!("hello workflow"));
}

#[tokio::test]
async fn handler_rejections_and_caps() {
    let (app, token, _state, dir) = setup().await;
    let (ws_id, root) = workspace_with_files(&app, &token, &dir).await;

    // Missing workspace binding: clear validation failure.
    let conv = conversation(&app, &token, None).await;
    let (s, run) = call(
        &app,
        "POST",
        "/api/v1/profiles/workflow-latest-file/run-workflow",
        &token,
        Some(json!({"conversation_id": conv, "params": {}})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{run}");
    let failed = wait_run(
        &app,
        &token,
        run["workflow_run_id"].as_str().unwrap(),
        &["failed"],
    )
    .await;
    let errors: Vec<String> = failed["transition_executions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["error_json"].to_string())
        .collect();
    assert!(
        errors
            .iter()
            .any(|e| e.contains("no workspace/worktree bound")),
        "{errors:?}"
    );

    // Directory escape rejected.
    let conv = conversation(&app, &token, Some(&ws_id)).await;
    let (s, run) = call(
        &app,
        "POST",
        "/api/v1/profiles/workflow-latest-file/run-workflow",
        &token,
        Some(json!({
            "conversation_id": conv,
            "params": {"directory": "../"},
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{run}");
    let failed = wait_run(
        &app,
        &token,
        run["workflow_run_id"].as_str().unwrap(),
        &["failed"],
    )
    .await;
    let errors: Vec<String> = failed["transition_executions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["error_json"].to_string())
        .collect();
    assert!(
        errors
            .iter()
            .any(|e| e.contains("not inside the bound workspace")),
        "{errors:?}"
    );

    // Symlink escape: read_first_line rejects, latest_file skips.
    #[cfg(unix)]
    {
        let outside = dir.join("outside.txt");
        std::fs::write(&outside, "secret-first-line\n").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link.txt")).unwrap();
        // link.txt is newest by link mtime but its target escapes:
        // latest_file must still pick new.csv.
        let (s, run) = call(
            &app,
            "POST",
            "/api/v1/profiles/workflow-latest-file/run-workflow",
            &token,
            Some(json!({"conversation_id": conv, "params": {}})),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{run}");
        let done = wait_run(
            &app,
            &token,
            run["workflow_run_id"].as_str().unwrap(),
            &["completed"],
        )
        .await;
        assert_eq!(end_payload(&done)["path"], json!("new.csv"));

        let def = json!({
            "schema_version": "raxor.workflow-template.v1",
            "places": [{"key": "start", "is_start": true}, {"key": "done", "is_end": true}],
            "transitions": [{"key": "read", "handler_key": "builtin.read_first_line",
                "args": {"path": "link.txt"}}],
            "arcs": [{"from": "start", "to": "read"}, {"from": "read", "to": "done"}]
        });
        let (s, tpl) = call(
            &app,
            "POST",
            "/api/v1/workflow-templates",
            &token,
            Some(json!({"name": "read-link", "definition": def, "publish": true})),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{tpl}");
        let (s, run) = call_headers(
            &app,
            "POST",
            "/api/v1/workflow-runs",
            &token,
            Some(json!({
                "conversation_id": conv, "template_id": tpl["id"],
                "workspace_id": ws_id, "params": {},
            })),
            &[("idempotency-key", "read-link-1")],
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{run}");
        let failed = wait_run(
            &app,
            &token,
            run["workflow_run_id"].as_str().unwrap(),
            &["failed"],
        )
        .await;
        let errors: Vec<String> = failed["transition_executions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["error_json"].to_string())
            .collect();
        assert!(
            errors
                .iter()
                .any(|e| e.contains("not inside the bound workspace")
                    || e.contains("escapes the bound workspace")),
            "{errors:?}"
        );
        assert!(!errors.iter().any(|e| e.contains("secret-first-line")));
    }

    // First-line cap: 9000-char line truncates to 8192.
    std::fs::write(
        root.join("long.txt"),
        format!("{}\nsecond\n", "x".repeat(9000)),
    )
    .unwrap();
    let def = json!({
        "schema_version": "raxor.workflow-template.v1",
        "places": [{"key": "start", "is_start": true}, {"key": "done", "is_end": true}],
        "transitions": [{"key": "read", "handler_key": "builtin.read_first_line",
            "args": {"path": "long.txt"}}],
        "arcs": [{"from": "start", "to": "read"}, {"from": "read", "to": "done"}]
    });
    let (s, tpl) = call(
        &app,
        "POST",
        "/api/v1/workflow-templates",
        &token,
        Some(json!({"name": "read-long", "definition": def, "publish": true})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{tpl}");
    let (s, run) = call_headers(
        &app,
        "POST",
        "/api/v1/workflow-runs",
        &token,
        Some(json!({
            "conversation_id": conv, "template_id": tpl["id"],
            "workspace_id": ws_id, "params": {},
        })),
        &[("idempotency-key", "read-long-1")],
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{run}");
    let done = wait_run(
        &app,
        &token,
        run["workflow_run_id"].as_str().unwrap(),
        &["completed"],
    )
    .await;
    let payload = end_payload(&done);
    assert_eq!(payload["truncated"], json!(true));
    assert_eq!(
        payload["first_line"].as_str().unwrap().chars().count(),
        8192
    );
}

#[tokio::test]
async fn ag_ui_workflow_profile_streams_result() {
    let (app, token, state, dir) = setup().await;
    let (ws_id, _root) = workspace_with_files(&app, &token, &dir).await;
    let conv = conversation(&app, &token, Some(&ws_id)).await;
    let (s, body) = call(
        &app,
        "POST",
        "/ag-ui",
        &token,
        Some(json!({
            "threadId": conv,
            "runId": "run-wf-1",
            "messages": [{
                "id": "msg-1", "role": "user",
                "content": "Show the first row of the latest file",
            }],
            "forwardedProps": {
                "conversationId": conv,
                "profileId": "workflow-latest-file",
                "workspaceId": ws_id,
            },
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let raw = body["raw"].as_str().unwrap_or("");
    assert!(raw.contains("RUN_STARTED"), "{raw}");
    assert!(raw.contains("raxor.workflow.run"), "{raw}");
    assert!(raw.contains("TEXT_MESSAGE_CONTENT"), "{raw}");
    assert!(raw.contains("new.csv"), "{raw}");
    assert!(raw.contains("new-header,cols"), "{raw}");
    assert!(raw.contains("RUN_FINISHED"), "{raw}");

    // Assistant message persisted; no ACP session created.
    let rows = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT role, content_json FROM messages WHERE conversation_id = ? ORDER BY sequence",
        &[json!(conv)],
    )
    .await
    .unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[1]["role"], json!("assistant"));
    assert!(rows[1]["content_json"]["text"]
        .as_str()
        .unwrap()
        .contains("new-header,cols"));
    let sessions =
        raxor_server::db::fetch_all(&state.pool, "SELECT COUNT(*) AS n FROM acp_sessions", &[])
            .await
            .unwrap();
    assert_eq!(sessions[0]["n"], json!(0));
    // Provider run links to the workflow run.
    let runs = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT status, workflow_run_id, profile_id FROM runs WHERE id = 'run-wf-1'",
        &[],
    )
    .await
    .unwrap();
    assert_eq!(runs[0]["status"], json!("completed"));
    assert_eq!(runs[0]["profile_id"], json!("workflow-latest-file"));
    assert!(runs[0]["workflow_run_id"].as_str().is_some());
}
