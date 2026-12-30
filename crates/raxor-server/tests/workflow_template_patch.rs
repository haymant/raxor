//! Template rename/archive (PATCH /api/v1/workflow-templates/{id}):
//! the escape hatch for duplicate names that make `/r` ambiguous.
//! Owner-only; system templates 403; archived templates leave the
//! default list and return via `?include_archived=true`.
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use raxor_server::{build_state, config::Config, router, AppState};
use serde_json::{json, Value};
use tower::ServiceExt;

async fn setup() -> (axum::Router, String, AppState) {
    let dir = std::env::temp_dir().join(format!("raxor-wf-patch-{}", raxor_core::new_id()));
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
    (router(state.clone()), token, state)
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

fn linear_def() -> Value {
    json!({
        "schema_version": "raxor.workflow-template.v1",
        "params": [],
        "places": [
            {"key": "start", "is_start": true},
            {"key": "done", "is_end": true}
        ],
        "transitions": [{"key": "map", "handler_key": "builtin.map"}],
        "arcs": [
            {"from": "start", "to": "map"},
            {"from": "map", "to": "done"}
        ]
    })
}

async fn create_template(app: &axum::Router, token: &str, name: &str) -> Value {
    let (s, tpl) = call(
        app,
        "POST",
        "/api/v1/workflow-templates",
        token,
        Some(json!({"name": name, "definition": linear_def(), "publish": true})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{tpl}");
    tpl
}

async fn listed_ids(app: &axum::Router, token: &str, uri: &str) -> Vec<String> {
    let (s, list) = call(app, "GET", uri, token, None).await;
    assert_eq!(s, StatusCode::OK, "{list}");
    list["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["id"].as_str().map(str::to_string))
        .collect()
}

#[tokio::test]
async fn patch_rename_archive_unarchive_owner_template() {
    let (app, token, _state) = setup().await;
    let tpl = create_template(&app, &token, "Dup").await;
    let id = tpl["id"].as_str().unwrap().to_string();
    let uri = format!("/api/v1/workflow-templates/{id}");

    // Rename (trimmed); response is the full template view.
    let (s, patched) = call(
        &app,
        "PATCH",
        &uri,
        &token,
        Some(json!({"name": "  Renamed  "})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{patched}");
    assert_eq!(patched["id"], json!(id));
    assert_eq!(patched["name"], json!("Renamed"));
    assert_eq!(patched["archived_at"], Value::Null);
    assert_eq!(
        patched["latest_published_revision"]["status"],
        json!("published")
    );

    // Archive: archived_at set, leaves the default list, still
    // gettable by id, visible with include_archived.
    let (s, patched) = call(&app, "PATCH", &uri, &token, Some(json!({"archived": true}))).await;
    assert_eq!(s, StatusCode::OK, "{patched}");
    assert_eq!(patched["name"], json!("Renamed"));
    let archived_at = patched["archived_at"].as_str().unwrap().to_string();
    assert!(!archived_at.is_empty());
    assert!(
        !listed_ids(&app, &token, "/api/v1/workflow-templates")
            .await
            .contains(&id),
        "archived template must leave the default list"
    );
    assert!(listed_ids(
        &app,
        &token,
        "/api/v1/workflow-templates?include_archived=true"
    )
    .await
    .contains(&id));
    let (s, got) = call(&app, "GET", &uri, &token, None).await;
    assert_eq!(s, StatusCode::OK, "{got}");
    assert_eq!(got["archived_at"], json!(archived_at));

    // Re-archiving is idempotent and keeps the original stamp.
    let (s, patched) = call(&app, "PATCH", &uri, &token, Some(json!({"archived": true}))).await;
    assert_eq!(s, StatusCode::OK, "{patched}");
    assert_eq!(patched["archived_at"], json!(archived_at));

    // Rename while archived + unarchive in one call.
    let (s, patched) = call(
        &app,
        "PATCH",
        &uri,
        &token,
        Some(json!({"name": "Back", "archived": false})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{patched}");
    assert_eq!(patched["name"], json!("Back"));
    assert_eq!(patched["archived_at"], Value::Null);
    assert!(listed_ids(&app, &token, "/api/v1/workflow-templates")
        .await
        .contains(&id));
}

#[tokio::test]
async fn patch_validation_system_and_other_owner() {
    let (app, token, _state) = setup().await;
    let tpl = create_template(&app, &token, "Mine").await;
    let id = tpl["id"].as_str().unwrap().to_string();
    let uri = format!("/api/v1/workflow-templates/{id}");

    // Validation: empty/blank/non-string name, non-boolean
    // archived, and an empty patch all 400 and change nothing.
    for body in [
        json!({"name": ""}),
        json!({"name": "   "}),
        json!({"name": 42}),
        json!({"name": "x".repeat(201)}),
        json!({"archived": "yes"}),
        json!({}),
        json!({"description": "not patchable here"}),
    ] {
        let (s, v) = call(&app, "PATCH", &uri, &token, Some(body.clone())).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{body}: {v}");
    }
    let (s, got) = call(&app, "GET", &uri, &token, None).await;
    assert_eq!(s, StatusCode::OK, "{got}");
    assert_eq!(got["name"], json!("Mine"));
    assert_eq!(got["archived_at"], Value::Null);

    // System template: 403 with human guidance, for both fields.
    for body in [json!({"name": "Hijack"}), json!({"archived": true})] {
        let (s, v) = call(
            &app,
            "PATCH",
            "/api/v1/workflow-templates/latest-file-first-row",
            &token,
            Some(body),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
        assert!(
            v["error"]
                .as_str()
                .unwrap_or("")
                .contains("system workflow templates cannot be renamed or archived"),
            "{v}"
        );
    }
    let (s, sys) = call(
        &app,
        "GET",
        "/api/v1/workflow-templates/latest-file-first-row",
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{sys}");
    assert_eq!(sys["name"], json!("Latest file · first row"));
    assert_eq!(sys["archived_at"], Value::Null);

    // Unknown id and another owner's template: 404, no leak.
    let (s, _) = call(
        &app,
        "PATCH",
        "/api/v1/workflow-templates/no-such-id",
        &token,
        Some(json!({"name": "x"})),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, key) = call(
        &app,
        "POST",
        "/api/v1/api-keys",
        &token,
        Some(json!({"name": "other", "scopes": ["read", "run", "approve"]})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{key}");
    let other = key["token"].as_str().unwrap();
    let (s, _) = call(&app, "PATCH", &uri, other, Some(json!({"name": "Stolen"}))).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = call(&app, "PATCH", &uri, other, Some(json!({"archived": true}))).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // OpenAPI documents the PATCH body.
    let (s, doc) = call(&app, "GET", "/api/v1/openapi.json", &token, None).await;
    assert_eq!(s, StatusCode::OK, "{doc}");
    let patch = &doc["paths"]["/api/v1/workflow-templates/{id}"]["patch"];
    assert!(
        patch["requestBody"]["content"]["application/json"]["schema"]["properties"]
            .get("archived")
            .is_some(),
        "{patch}"
    );
    assert!(patch["responses"].get("403").is_some(), "{patch}");
}
