use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use raxor_server::{build_state, config::Config, router};
use serde_json::{json, Value};
use tower::ServiceExt;

async fn setup() -> (axum::Router, String, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("raxor-w1-{}", raxor_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = Config {
        database_url: format!("sqlite://{}/test.db", dir.display()),
        lake_dir: dir.join("lake"),
        admin_api_key: Some("admin-secret".into()),
        bootstrap_keys_env: None,
        public_origin: None,
        bind: "127.0.0.1:0".into(),
        fake_agent_bin: "raxor-fake-agent".into(),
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
    (router(state), token, dir)
}

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        req = req.header("authorization", format!("Bearer {t}"));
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
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap();
    let v: Value =
        serde_json::from_slice(&bytes).unwrap_or(json!({"raw": String::from_utf8_lossy(&bytes)}));
    (status, v)
}

#[tokio::test]
async fn auth_and_crud_and_workspace() {
    let (app, token, dir) = setup().await;
    // Health public, everything else fail-closed.
    let (s, _) = call(&app, "GET", "/api/v1/health", None, None).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = call(&app, "GET", "/api/v1/conversations", None, None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _) = call(&app, "GET", "/api/v1/conversations", Some("bogus"), None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    // Workspace registration canonicalizes + detects git.
    let ws_dir = dir.join("repo");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let (s, ws) = call(
        &app,
        "POST",
        "/api/v1/workspaces",
        Some(&token),
        Some(
            json!({"name": "repo", "root_path": ws_dir.to_str().unwrap(),
                    "policy_json": {"version": 1, "access": "read_write"}}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{ws}");
    let ws_id = ws["id"].as_str().unwrap().to_string();
    // Duplicate root -> conflict.
    let (s, dup) = call(
        &app,
        "POST",
        "/api/v1/workspaces",
        Some(&token),
        Some(json!({"name": "repo2", "root_path": ws_dir.to_str().unwrap()})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{dup}");
    // Bad policy rejected.
    let (s, _) = call(
        &app,
        "POST",
        "/api/v1/workspaces",
        Some(&token),
        Some(json!({"name": "x", "root_path": ws_dir.to_str().unwrap(),
                    "policy_json": {"bogus": 1}})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // Conversation bound to workspace, archive/restore.
    let (s, conv) = call(
        &app,
        "POST",
        "/api/v1/conversations",
        Some(&token),
        Some(json!({"title": "hello", "primary_workspace_id": ws_id})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{conv}");
    let conv_id = conv["id"].as_str().unwrap().to_string();
    let (s, c) = call(
        &app,
        "POST",
        &format!("/api/v1/conversations/{conv_id}/archive"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(c["status"], "archived");
    let (s, c) = call(
        &app,
        "POST",
        &format!("/api/v1/conversations/{conv_id}/restore"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(c["status"], "active");

    // Session nested create/list.
    let (s, sess) = call(
        &app,
        "POST",
        &format!("/api/v1/conversations/{conv_id}/sessions"),
        Some(&token),
        Some(json!({"agent_id": "fake"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{sess}");
    let (s, list) = call(
        &app,
        "GET",
        &format!("/api/v1/conversations/{conv_id}/sessions"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(list["items"].as_array().unwrap().len(), 1);

    // Profile versioning: patch creates new revision.
    let (s, p) = call(
        &app,
        "POST",
        "/api/v1/profiles",
        Some(&token),
        Some(json!({"id": "coding", "name": "Coding", "agent_id": "copilot"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{p}");
    assert_eq!(p["revision"], 1);
    let (s, p) = call(
        &app,
        "PATCH",
        "/api/v1/profiles/coding",
        Some(&token),
        Some(json!({"model_id": "gpt-x"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{p}");
    assert_eq!(p["revision"], 2);
    let (s, revs) = call(
        &app,
        "GET",
        "/api/v1/profiles/coding/revisions",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(revs["items"].as_array().unwrap().len(), 2);

    // Worktree under lake (non-git workspace -> plain dir).
    let (s, wt) = call(
        &app,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/worktrees"),
        Some(&token),
        Some(json!({"branch": "feat/x", "conversation_id": conv_id})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{wt}");
    assert!(wt["root_path"].as_str().unwrap().contains("worktrees"));

    // API keys: create (admin scope via bootstrap), use, revoke.
    let (s, key) = call(
        &app,
        "POST",
        "/api/v1/api-keys",
        Some(&token),
        Some(json!({"name": "reader", "scopes": ["read"]})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{key}");
    let reader = key["token"].as_str().unwrap().to_string();
    let (s, _) = call(&app, "GET", "/api/v1/conversations", Some(&reader), None).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = call(
        &app,
        "POST",
        "/api/v1/conversations",
        Some(&reader),
        Some(json!({"title": "nope"})),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let key_id = key["id"].as_str().unwrap().to_string();
    let (s, _) = call(
        &app,
        "DELETE",
        &format!("/api/v1/api-keys/{key_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = call(&app, "GET", "/api/v1/conversations", Some(&reader), None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    // Approval decision idempotency + Always Allow grant.
    let (s, ap) = call(
        &app,
        "POST",
        "/api/v1/approvals",
        Some(&token),
        Some(
            json!({"capability": "shell.exec", "conversation_id": conv_id,
                    "target_json": {"pattern": "cargo test*"}}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{ap}");
    let ap_id = ap["id"].as_str().unwrap().to_string();
    let (s, d) = call(
        &app,
        "POST",
        &format!("/api/v1/approvals/{ap_id}/decision"),
        Some(&token),
        Some(json!({"decision": "always_allow"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{d}");
    assert_eq!(d["status"], "approved");
    let (s, _) = call(
        &app,
        "POST",
        &format!("/api/v1/approvals/{ap_id}/decision"),
        Some(&token),
        Some(json!({"decision": "always_allow"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "idempotent replay");
    let (s, _) = call(
        &app,
        "POST",
        &format!("/api/v1/approvals/{ap_id}/decision"),
        Some(&token),
        Some(json!({"decision": "deny"})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, grants) = call(&app, "GET", "/api/v1/capability-grants", Some(&token), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(grants["items"].as_array().unwrap().len(), 1);

    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn artifact_roundtrip() {
    let (app, token, dir) = setup().await;
    let boundary = "raxorboundary";
    let body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"name\"\r\n\r\nnote\r\n\
         --{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"note.txt\"\r\n\
         Content-Type: text/plain\r\n\r\nhello artifact\r\n--{boundary}--\r\n"
    );
    let req = Request::builder()
        .method("POST")
        .uri("/api/v1/artifacts")
        .header("authorization", format!("Bearer {token}"))
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::CREATED);
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap();
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    let id = v["id"].as_str().unwrap().to_string();
    assert_eq!(v["byte_size"], 14);
    assert!(v["storage_key"]
        .as_str()
        .unwrap()
        .starts_with("conversations/"));
    let (s, dl) = call(
        &app,
        "GET",
        &format!("/api/v1/artifacts/{id}/download"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(dl["raw"], "hello artifact");
    let (s, _) = call(
        &app,
        "DELETE",
        &format!("/api/v1/artifacts/{id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = call(
        &app,
        "GET",
        &format!("/api/v1/artifacts/{id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    std::fs::remove_dir_all(&dir).ok();
}

/// Postgres migration+CRUD — runs in CI where RAXOR_TEST_POSTGRES_URL is set;
/// locally could_not_run (no psql/postgres on build VM).
#[tokio::test]
async fn postgres_migrations_when_configured() {
    let Ok(url) = std::env::var("RAXOR_TEST_POSTGRES_URL") else {
        eprintln!("could_not_run: RAXOR_TEST_POSTGRES_URL unset");
        return;
    };
    let dir = std::env::temp_dir().join(format!("raxor-pg-{}", raxor_core::new_id()));
    let cfg = Config {
        database_url: url,
        lake_dir: dir.clone(),
        admin_api_key: None,
        bootstrap_keys_env: None,
        public_origin: None,
        bind: "127.0.0.1:0".into(),
        fake_agent_bin: "raxor-fake-agent".into(),
        acp_tunnel_token: None,
        remote_acp_url: None,
        max_artifact_bytes: 1024,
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
    let rows = raxor_server::db::fetch_all(&state.pool, "SELECT * FROM agents", &[])
        .await
        .unwrap();
    assert!(rows.len() >= 2);
}
