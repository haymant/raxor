//! Wave D3 acceptance: effects/leases ops (unknown-effect operator
//! resolution exactly once + audit, lease claim/fencing/release).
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
    setup_with_origin(None).await
}

async fn setup_with_origin(
    public_origin: Option<String>,
) -> (axum::Router, String, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("raxor-wa-{}", raxor_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = Config {
        database_url: format!("sqlite://{}/raxor.db", dir.display()),
        lake_dir: dir.join("lake"),
        admin_api_key: None,
        bootstrap_keys_env: None,
        public_origin,
        bind: "127.0.0.1:0".into(),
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
    (router(state), token, dir)
}

async fn req(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> (StatusCode, axum::http::HeaderMap, String) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        b = b.header("authorization", format!("Bearer {t}"));
    }
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    let body = match body {
        Some(v) => {
            b = b.header("content-type", "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let res = app.clone().oneshot(b.body(body).unwrap()).await.unwrap();
    let status = res.status();
    let hdrs = res.headers().clone();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 24)
        .await
        .unwrap();
    (status, hdrs, String::from_utf8_lossy(&bytes).to_string())
}

async fn post(app: &axum::Router, uri: &str, token: &str, body: Value) -> (StatusCode, String) {
    let (s, _, b) = req(app, "POST", uri, Some(token), &[], Some(body)).await;
    (s, b)
}

async fn get_json(app: &axum::Router, uri: &str, token: &str) -> Value {
    let (s, _, b) = req(app, "GET", uri, Some(token), &[], None).await;
    assert_eq!(s, StatusCode::OK, "GET {uri}: {b}");
    serde_json::from_str(&b).unwrap()
}

#[tokio::test]
async fn unknown_effect_resolved_once_second_rejected_and_audited() {
    let (app, token, _dir) = setup().await;
    // Record an unknown effect; idempotent replay returns same row.
    let (s, b) = post(
        &app,
        "/api/v1/workflow-effects",
        &token,
        json!({
            "idempotency_key": "eff-1", "status": "unknown",
            "transition_id": "tool", "intent": {"op": "send"}
        }),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let effect: Value = serde_json::from_str(&b).unwrap();
    let id = effect["id"].as_str().unwrap().to_string();
    let (s, b) = post(
        &app,
        "/api/v1/workflow-effects",
        &token,
        json!({
            "idempotency_key": "eff-1", "status": "unknown"
        }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(serde_json::from_str::<Value>(&b).unwrap()["id"], json!(id));

    // Resolve once: accepted, provenance recorded.
    let (s, b) = post(
        &app,
        &format!("/api/v1/workflow-effects/{id}/resolve"),
        &token,
        json!({"resolution": "succeeded", "note": "provider confirmed",
            "decided_by": "operator", "idempotency_key": "res-1"}),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let resolved: Value = serde_json::from_str(&b).unwrap();
    assert_eq!(resolved["status"], "succeeded");
    assert_eq!(resolved["resolved_by"], "operator");
    assert!(resolved["resolved_at"].as_str().is_some());

    // Idempotent replay of the accepted resolution: still OK.
    let (s, _) = post(
        &app,
        &format!("/api/v1/workflow-effects/{id}/resolve"),
        &token,
        json!({"resolution": "succeeded", "idempotency_key": "res-1"}),
    )
    .await;
    assert_eq!(s, StatusCode::OK);

    // Second, different resolution: rejected 409 and audited.
    let (s, b) = post(
        &app,
        &format!("/api/v1/workflow-effects/{id}/resolve"),
        &token,
        json!({"resolution": "failed", "decided_by": "operator"}),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{b}");
    let audit = get_json(
        &app,
        &format!("/api/v1/workflow-effects/{id}/resolutions"),
        &token,
    )
    .await;
    let rows = audit["items"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{audit}");
    assert_eq!(rows[0]["outcome"], "accepted");
    assert_eq!(rows[1]["outcome"], "rejected");
    assert_eq!(rows[1]["resolution"], "failed");

    // List filter sees the resolved effect.
    let list = get_json(&app, "/api/v1/workflow-effects?status=succeeded", &token).await;
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn lease_claim_conflict_expiry_fencing_and_release() {
    let (app, token, _dir) = setup().await;
    let future = "2999-01-01T00:00:00Z";
    let (s, b) = post(
        &app,
        "/api/v1/workflow-leases",
        &token,
        json!({
            "token_id": "tok1", "transition_id": "tool", "owner_id": "w1",
            "lease_expires_at": future
        }),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let lease: Value = serde_json::from_str(&b).unwrap();
    let lease_id = lease["id"].as_str().unwrap().to_string();

    // Another owner cannot claim while active.
    let (s, _) = post(
        &app,
        "/api/v1/workflow-leases",
        &token,
        json!({
            "token_id": "tok1", "transition_id": "tool", "owner_id": "w2",
            "lease_expires_at": future
        }),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);

    // Release by non-owner rejected; by owner ok.
    let (s, _) = post(
        &app,
        &format!("/api/v1/workflow-leases/{lease_id}/release"),
        &token,
        json!({"owner_id": "w2"}),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, b) = post(
        &app,
        &format!("/api/v1/workflow-leases/{lease_id}/release"),
        &token,
        json!({"owner_id": "w1"}),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(
        serde_json::from_str::<Value>(&b).unwrap()["status"],
        "released"
    );

    // Expired lease reclaimed with bumped fencing epoch.
    let (s, b) = post(
        &app,
        "/api/v1/workflow-leases",
        &token,
        json!({
            "token_id": "tok2", "transition_id": "tool", "owner_id": "w1",
            "lease_expires_at": "2000-01-01T00:00:00Z", "fencing_epoch": 3
        }),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let (s, b) = post(
        &app,
        "/api/v1/workflow-leases",
        &token,
        json!({
            "token_id": "tok2", "transition_id": "tool", "owner_id": "w2",
            "lease_expires_at": future
        }),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(
        serde_json::from_str::<Value>(&b).unwrap()["fencing_epoch"],
        4
    );

    let list = get_json(&app, "/api/v1/workflow-leases?status=active", &token).await;
    assert!(list["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|l| l["owner_id"] == "w2"));
}
