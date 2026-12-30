//! RSI Wave 3 contract runtime (RSI-PLAN §3/§7): DSL publish
//! persists contracts+source, $param resolution, requires
//! pre-check / ensures post-check with contract_violation
//! routing, effect audit events, publish gates.
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use raxor_server::{build_state, config::Config, router, AppState};
use serde_json::{json, Value};
use tower::ServiceExt;

async fn setup(enabled: bool) -> (axum::Router, String, AppState) {
    let dir = std::env::temp_dir().join(format!("raxor-wf1-{}", raxor_core::new_id()));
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

async fn conversation(app: &axum::Router, token: &str) -> String {
    let (s, conv) = call(
        app,
        "POST",
        "/api/v1/conversations",
        Some(token),
        Some(json!({"title": "wf"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{conv}");
    conv["id"].as_str().unwrap().to_string()
}

async fn wait_status(app: &axum::Router, token: &str, run_id: &str, want: &[&str]) -> Value {
    for _ in 0..200 {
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

async fn launch(
    app: &axum::Router,
    token: &str,
    template_id: &str,
    params: Value,
    key: &str,
) -> String {
    let conv = conversation(app, token).await;
    let (s, run) = call_headers(
        app,
        "POST",
        "/api/v1/workflow-runs",
        Some(token),
        Some(json!({"conversation_id": conv, "template_id": template_id, "params": params})),
        &[("idempotency-key", key)],
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{run}");
    run["workflow_run_id"].as_str().unwrap().to_string()
}

async fn events(state: &AppState, run_id: &str) -> Vec<Value> {
    raxor_server::db::fetch_all(&state.pool,
        "SELECT kind, payload_json FROM workflow_events WHERE workflow_run_id = ? ORDER BY sequence",
        &[json!(run_id)]).await.unwrap()
}

#[tokio::test]
async fn dsl_publish_persists_contracts_and_run_monitors_them() {
    let (app, token, state) = setup(true).await;
    let src = "\
workflow greeting {
  param name: string required;
  seq {
    step greet = handler builtin.map(set = {greeting: params.name})
      ensures exists(output.greeting)
      effects [pure];
  }
}
";
    let (s, body) = call(
        &app,
        "POST",
        "/api/v1/workflows/dsl/publish",
        Some(&token),
        Some(json!({"source": src})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    assert_eq!(body["revision"]["status"], json!("published"));
    assert_eq!(body["revision"]["dsl_source"], json!(src));
    let contracts = body["revision"]["contracts_json"].as_array().unwrap();
    assert_eq!(contracts.len(), 1, "{body}");
    assert_eq!(contracts[0]["transition"], json!("greet"));
    assert!(body["contracts_hash"]
        .as_str()
        .is_some_and(|h| h.len() == 64));
    let template_id = body["template_id"].as_str().unwrap().to_string();

    let run_id = launch(&app, &token, &template_id, json!({"name": "li"}), "c1").await;
    let done = wait_status(&app, &token, &run_id, &["completed"]).await;
    // $param placeholder resolved into handler args.
    let end = done["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["place_key"] == "done" && t["state"] == "active")
        .expect("done token");
    assert_eq!(end["payload_json"]["greeting"], json!("li"), "{done}");
    let ev = events(&state, &run_id).await;
    assert!(
        ev.iter().any(|e| e["kind"] == "ContractChecked"
            && e["payload_json"]["phase"] == "ensures"
            && e["payload_json"]["passed"] == json!(true)),
        "{ev:?}"
    );
    assert!(
        ev.iter().any(|e| e["kind"] == "ContractEffectAudit"
            && e["payload_json"]["undeclared"] == json!([])
            && e["payload_json"]["sandbox_backend"] == json!("none")),
        "{ev:?}"
    );
}

#[tokio::test]
async fn ensures_violation_routes_to_error_place() {
    let (app, token, state) = setup(true).await;
    // Tier-laundering attempt: fast-glance tier out, ensures
    // demands tier2_llm. Must not reach done.
    let src = "\
workflow review_gate {
  net {
    place start start;
    place done end;
    place quarantined end;
    transition extract = handler builtin.map(set = {tier: \"tier1_onnx\"})
      ensures output.tier == \"tier2_llm\"
      effects [pure]
      on_error quarantined;
    arc start -> extract;
    arc extract -> done;
  }
}
";
    let (s, body) = call(
        &app,
        "POST",
        "/api/v1/workflows/dsl/publish",
        Some(&token),
        Some(json!({"source": src})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let template_id = body["template_id"].as_str().unwrap().to_string();
    let run_id = launch(&app, &token, &template_id, json!({}), "c2").await;
    let done = wait_status(&app, &token, &run_id, &["completed", "failed"]).await;
    let tokens = done["tokens"].as_array().unwrap();
    assert!(
        tokens
            .iter()
            .any(|t| t["place_key"] == "quarantined" && t["state"] == "active"),
        "{done}"
    );
    assert!(
        !tokens
            .iter()
            .any(|t| t["place_key"] == "done" && t["state"] == "active"),
        "{done}"
    );
    let exec = &done["transition_executions"].as_array().unwrap()[0];
    assert_eq!(exec["status"], json!("failed"), "{done}");
    assert_eq!(exec["error_class"], json!("contract_violation"), "{done}");
    let ev = events(&state, &run_id).await;
    assert!(
        ev.iter().any(|e| e["kind"] == "ContractViolation"
            && e["payload_json"]["phase"] == "ensures"
            && e["payload_json"]["error_place"] == json!("quarantined")),
        "{ev:?}"
    );
}

#[tokio::test]
async fn requires_precheck_enforced_without_guard_projection() {
    let (app, token, state) = setup(true).await;
    // JSON-authored contract: requires is NOT in the transition
    // guard, so only the Wave 3 pre-check can enforce it.
    let def = json!({
        "schema_version": "raxor.workflow-template.v1",
        "params": [{"name": "name", "type": "string", "required": true}],
        "places": [{"key": "start", "is_start": true}, {"key": "done", "is_end": true}],
        "transitions": [{"key": "map", "handler_key": "builtin.map"}],
        "arcs": [{"from": "start", "to": "map"}, {"from": "map", "to": "done"}]
    });
    let contracts = json!([{
        "transition": "map",
        "requires": {"op": "eq", "path": "/params/name", "value": "expected"},
        "effects": ["pure"]
    }]);
    let (s, tpl) = call(
        &app,
        "POST",
        "/api/v1/workflow-templates",
        Some(&token),
        Some(
            json!({"name": "guarded", "definition": def, "contracts": contracts, "publish": true}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{tpl}");
    assert_eq!(
        tpl["revision"]["contracts_json"].as_array().unwrap().len(),
        1
    );
    let template_id = tpl["id"].as_str().unwrap().to_string();
    let run_id = launch(&app, &token, &template_id, json!({"name": "other"}), "c3").await;
    let done = wait_status(&app, &token, &run_id, &["failed", "completed"]).await;
    assert_eq!(done["status"], json!("failed"), "{done}");
    let exec = &done["transition_executions"].as_array().unwrap()[0];
    assert_eq!(exec["error_class"], json!("contract_violation"), "{done}");
    let ev = events(&state, &run_id).await;
    assert!(
        ev.iter()
            .any(|e| e["kind"] == "ContractViolation" && e["payload_json"]["phase"] == "requires"),
        "{ev:?}"
    );
}

#[tokio::test]
async fn publish_gates_block_effect_underdeclaration_and_missing_tier_guard() {
    let (app, token, _state) = setup(true).await;
    let pure_agent = "\
workflow bad_effects {
  seq {
    step think = agent_task(profile_id = \"default\", instruction = \"x\")
      effects [pure];
  }
}
";
    let (s, body) = call(
        &app,
        "POST",
        "/api/v1/workflows/dsl/publish",
        Some(&token),
        Some(json!({"source": pure_agent})),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(
        body.to_string().contains("contract_effect_underdeclared"),
        "{body}"
    );
    // Same finding surfaces as a check diagnostic with a span.
    let (s, body) = call(
        &app,
        "POST",
        "/api/v1/workflows/dsl/check",
        Some(&token),
        Some(json!({"source": pure_agent})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], json!(false), "{body}");
    assert!(
        body["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(
                |d| d["code"] == "contract_effect_underdeclared" && d["line"].as_u64().unwrap() > 1
            ),
        "{body}"
    );

    let no_tier_guard = "\
workflow publish_claims {
  net {
    place start start color Claim;
    place done end;
    transition publish_pack = handler builtin.map() effects [pure];
    arc start -> publish_pack;
    arc publish_pack -> done;
  }
}
";
    let (s, body) = call(
        &app,
        "POST",
        "/api/v1/workflows/dsl/publish",
        Some(&token),
        Some(json!({"source": no_tier_guard})),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body.to_string().contains("tier_guard_missing"), "{body}");
}
