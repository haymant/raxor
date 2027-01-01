//! HITL handoff (docs/HITL-HANDOFF.md): API create/export/
//! result/accept/reject, fail-closed quote validation, tier2_llm
//! ingest with external-agent provenance, idempotent accept, and
//! the raxor.hitl_handoff workflow handler parking in
//! waiting_gate until owner accept (plus timeout).
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use raxor_server::{build_state, config::Config, router, AppState};
use serde_json::{json, Value};
use tower::ServiceExt;

async fn setup() -> (axum::Router, String, AppState) {
    let dir = std::env::temp_dir().join(format!("raxor-handoff-{}", raxor_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = Config {
        database_url: format!("sqlite://{}/raxor.db", dir.display()),
        lake_dir: dir.join("lake"),
        admin_api_key: None,
        bootstrap_keys_env: None,
        public_origin: None,
        bind: "127.0.0.1:0".into(),
        fake_agent_bin: "raxor-fake-agent".into(),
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

async fn call_raw(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, String, String) {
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
    let content_type = res
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let bytes = axum::body::to_bytes(res.into_body(), 4 << 20)
        .await
        .unwrap();
    (
        status,
        content_type,
        String::from_utf8_lossy(&bytes).to_string(),
    )
}

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (status, _, text) = call_raw(app, method, uri, token, body).await;
    let v: Value = serde_json::from_str(&text).unwrap_or(json!({"raw": text}));
    (status, v)
}

fn provenance() -> Value {
    json!({"agent": "external-chat", "model": "some-model", "date": "2027-01-01T00:00:00Z"})
}

#[tokio::test]
async fn api_create_export_result_accept_idempotent() {
    let (app, token, _state) = setup().await;
    // Auth required.
    let (s, _) = call(&app, "GET", "/api/v1/handoffs", None, None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    let (s, created) = call(
        &app,
        "POST",
        "/api/v1/handoffs",
        Some(&token),
        Some(json!({
            "kind": "extract_claims",
            "transcript": "Acme said we are raising our full-year guidance today.\n\nBeta Corp cut its outlook.",
            "refs": ["podcast:ep1"],
            "idempotency_key": "api-test-1",
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{created}");
    assert_eq!(created["created"], json!(true));
    assert_eq!(created["status"], "pending");
    let id = created["id"].as_str().unwrap().to_string();
    assert_eq!(created["packet"]["task_id"], json!(id));
    assert!(created["packet"]["input"]["chunks"].is_array());

    // Idempotent create replay.
    let (s, replay) = call(
        &app,
        "POST",
        "/api/v1/handoffs",
        Some(&token),
        Some(json!({
            "kind": "extract_claims",
            "transcript": "Acme said we are raising our full-year guidance today.\n\nBeta Corp cut its outlook.",
            "refs": ["podcast:ep1"],
            "idempotency_key": "api-test-1",
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{replay}");
    assert_eq!(replay["created"], json!(false));
    assert_eq!(replay["id"], json!(id));

    // Exports.
    let (s, ct, md) = call_raw(
        &app,
        "GET",
        &format!("/api/v1/handoffs/{id}/export.md"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert!(ct.contains("text/markdown"), "{ct}");
    assert!(md.contains("How to reply") && md.contains(&id), "{md}");
    let (s, packet) = call(
        &app,
        "GET",
        &format!("/api/v1/handoffs/{id}/export.json"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{packet}");
    assert_eq!(packet["kind"], "extract_claims");
    assert_eq!(packet["provenance_required"], json!(true));

    // Accept before submit -> 409.
    let (s, _) = call(
        &app,
        "POST",
        &format!("/api/v1/handoffs/{id}/accept"),
        Some(&token),
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);

    // Invalid quote -> 422 line-level errors, still pending.
    let (s, body) = call(
        &app,
        "POST",
        &format!("/api/v1/handoffs/{id}/result"),
        Some(&token),
        Some(json!({
            "result": {"claims": [{"text": "x", "entity": "Acme", "quote": "not in the transcript"}]},
            "provenance": provenance(),
        })),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["errors"][0]["path"], "$.claims[0].quote");

    // Valid fenced result -> submitted with preview.
    let fenced = "```json\n{\"claims\": [{\"text\": \"Acme raised guidance\", \"entity\": \"Acme Corp\", \"entity_kind\": \"company\", \"quote\": \"we are raising our full-year guidance\", \"direction\": \"positive\"}, {\"text\": \"Beta cut outlook\", \"entity\": \"Beta Corp\", \"quote\": \"Beta Corp cut its outlook\"}]}\n```";
    let (s, submitted) = call(
        &app,
        "POST",
        &format!("/api/v1/handoffs/{id}/result"),
        Some(&token),
        Some(json!({"result_text": fenced, "provenance": provenance()})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{submitted}");
    assert_eq!(submitted["status"], "submitted");
    assert_eq!(submitted["preview"]["claims"], json!(2));
    assert_eq!(submitted["preview"]["quotes_verified"], json!(2));

    // Accept ingests Entity + Claim tokens at tier2_llm.
    let (s, accepted) = call(
        &app,
        "POST",
        &format!("/api/v1/handoffs/{id}/accept"),
        Some(&token),
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{accepted}");
    assert_eq!(accepted["status"], "accepted");
    let token_ids = accepted["accepted"]["token_ids"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(token_ids.len(), 4, "2 entities + 2 claims: {accepted}");

    let (s, claims) = call(
        &app,
        "GET",
        "/api/v1/token-lake/tokens?color=Claim",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{claims}");
    assert_eq!(claims["count"], json!(2));
    let claim = &claims["items"][0];
    assert_eq!(claim["tier"], "tier2_llm");
    assert_eq!(claim["producer"]["kind"], "human");
    assert!(
        claim["producer"]["tier_raise_by"]
            .as_str()
            .unwrap()
            .contains("external_agent:external-chat/some-model"),
        "{claim}"
    );
    assert_eq!(claim["payload"]["handoff_id"], json!(id));
    assert!(claim["payload"]["claim_id"]
        .as_str()
        .unwrap()
        .starts_with("handoff-claim-"));
    assert!(claim["payload"]["entity_id"].is_string());

    // Idempotent accept replay: same token_ids, no new tokens.
    let (s, again) = call(
        &app,
        "POST",
        &format!("/api/v1/handoffs/{id}/accept"),
        Some(&token),
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{again}");
    assert_eq!(again["accepted"]["token_ids"], json!(token_ids));
    let (_, claims) = call(
        &app,
        "GET",
        "/api/v1/token-lake/tokens?color=Claim",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(claims["count"], json!(2));

    // List + detail audit trail.
    let (s, list) = call(
        &app,
        "GET",
        "/api/v1/handoffs?status=accepted",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{list}");
    assert_eq!(list["count"], json!(1));
    let (_, detail) = call(
        &app,
        "GET",
        &format!("/api/v1/handoffs/{id}"),
        Some(&token),
        None,
    )
    .await;
    let events: Vec<&str> = detail["audit_events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["event"].as_str().unwrap())
        .collect();
    assert_eq!(events, ["created", "result_submitted", "accepted"]);
}

async fn publish_and_launch(app: &axum::Router, token: &str, src: &str, key: &str) -> String {
    let (s, body) = call(
        app,
        "POST",
        "/api/v1/workflows/dsl/publish",
        Some(token),
        Some(json!({"source": src})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let template_id = body["template_id"].as_str().unwrap().to_string();
    let (s, conv) = call(
        app,
        "POST",
        "/api/v1/conversations",
        Some(token),
        Some(json!({"title": "handoff"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{conv}");
    let conv_id = conv["id"].as_str().unwrap().to_string();
    let req = Request::builder()
        .method("POST")
        .uri("/api/v1/workflow-runs")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .header("idempotency-key", key)
        .body(Body::from(
            json!({"conversation_id": conv_id, "template_id": template_id, "params": {}})
                .to_string(),
        ))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::CREATED);
    let bytes = axum::body::to_bytes(res.into_body(), 4 << 20)
        .await
        .unwrap();
    let run: Value = serde_json::from_slice(&bytes).unwrap();
    run["workflow_run_id"].as_str().unwrap().to_string()
}

async fn wait_run_status(app: &axum::Router, token: &str, run_id: &str, want: &[&str]) -> Value {
    for _ in 0..400 {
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

#[tokio::test]
async fn workflow_handler_parks_until_accept() {
    let (app, token, _state) = setup().await;
    let src = "\
workflow hitl_extract {
  seq {
    step make = handler builtin.map(set = {transcript: \"Acme said we are raising our full-year guidance today.\"})
      effects [pure];
    step ask = handler raxor.hitl_handoff(kind = \"extract_claims\", timeout_secs = 60, poll_interval_ms = 50)
      ensures exists(output.handoff_id)
      effects [local_idempotent];
  }
}
";
    let run_id = publish_and_launch(&app, &token, src, "hitl1").await;
    // Run parks in waiting_gate with a pending handoff.
    let parked = wait_run_status(&app, &token, &run_id, &["waiting_gate"]).await;
    assert_eq!(parked["status"], "waiting_gate");
    let mut handoff_id = String::new();
    for _ in 0..200 {
        let (_, list) = call(
            &app,
            "GET",
            "/api/v1/handoffs?status=pending",
            Some(&token),
            None,
        )
        .await;
        if list["count"] == json!(1) {
            handoff_id = list["items"][0]["id"].as_str().unwrap().to_string();
            assert_eq!(list["items"][0]["origin"]["type"], "workflow");
            assert_eq!(list["items"][0]["origin"]["run_id"], json!(run_id));
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(!handoff_id.is_empty(), "workflow handoff never appeared");

    let (s, submitted) = call(
        &app,
        "POST",
        &format!("/api/v1/handoffs/{handoff_id}/result"),
        Some(&token),
        Some(json!({
            "result": {"claims": [{"text": "Acme raised guidance", "entity": "Acme", "quote": "we are raising our full-year guidance"}]},
            "provenance": provenance(),
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{submitted}");
    // Submitted alone does not resume the workflow.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let (_, run) = call(
        &app,
        "GET",
        &format!("/api/v1/workflow-runs/{run_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(run["status"], "waiting_gate", "{run}");

    let (s, accepted) = call(
        &app,
        "POST",
        &format!("/api/v1/handoffs/{handoff_id}/accept"),
        Some(&token),
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{accepted}");
    let done = wait_run_status(&app, &token, &run_id, &["completed"]).await;
    let end = done["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["place_key"] == "done" && t["state"] == "active")
        .unwrap();
    assert_eq!(
        end["payload_json"]["handoff_id"],
        json!(handoff_id),
        "{done}"
    );
    assert_eq!(
        end["payload_json"]["token_ids"].as_array().unwrap().len(),
        2
    );
    assert!(end["payload_json"]["packet_hash"].is_string());
    assert!(end["payload_json"]["result_hash"].is_string());
    assert_eq!(end["payload_json"]["result"]["claims"][0]["entity"], "Acme");
}

#[tokio::test]
async fn workflow_handler_timeout_and_reject() {
    let (app, token, _state) = setup().await;
    let src = "\
workflow hitl_timeout {
  seq {
    step ask = handler raxor.hitl_handoff(kind = \"custom\", content = \"summarise this\", timeout_secs = 1, poll_interval_ms = 50)
      effects [local_idempotent];
  }
}
";
    let run_id = publish_and_launch(&app, &token, src, "hitl-timeout").await;
    let failed = wait_run_status(&app, &token, &run_id, &["failed"]).await;
    let text = failed.to_string();
    assert!(text.contains("handoff_timeout"), "{failed}");
    // Handoff stays open after workflow timeout.
    let (_, list) = call(
        &app,
        "GET",
        "/api/v1/handoffs?status=pending",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(list["count"], json!(1), "{list}");
    let id = list["items"][0]["id"].as_str().unwrap().to_string();
    let (s, rejected) = call(
        &app,
        "POST",
        &format!("/api/v1/handoffs/{id}/reject"),
        Some(&token),
        Some(json!({"reason": "no longer needed"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{rejected}");
    assert_eq!(rejected["status"], "rejected");
}
