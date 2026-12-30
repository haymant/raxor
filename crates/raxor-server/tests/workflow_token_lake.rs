//! RSI Wave 4 (RSI-PLAN §5 token lake + §9 sub-workflow):
//! append-only typed tokens, tier guards, known_at<=as_of,
//! lineage, JSONL/CSV/Qlib export + manifest, lake_put/query
//! workflow producers, subworkflow dispatch bounds/cancel.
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

async fn put(app: &axum::Router, token: &str, body: Value) -> (StatusCode, Value) {
    call(
        app,
        "POST",
        "/api/v1/token-lake/tokens",
        Some(token),
        Some(body),
    )
    .await
}

#[tokio::test]
async fn lake_put_query_as_of_tier_guard_and_append_only() {
    let (app, token, state) = setup(true).await;
    let (s, colors) = call(&app, "GET", "/api/v1/token-lake/colors", Some(&token), None).await;
    assert_eq!(s, StatusCode::OK, "{colors}");
    assert_eq!(colors["items"].as_array().unwrap().len(), 6);

    // Schema validation.
    let (s, body) = put(
        &app,
        &token,
        json!({"color": "Claim", "payload": {"claim_id": "x"}}),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body}");

    // Tier laundering via API producer blocked.
    let (s, body) = put(
        &app,
        &token,
        json!({
            "color": "Claim",
            "payload": {"claim_id": "c1", "entity_id": "NVDA", "tier": "tier2_llm",
                        "known_at": "2026-12-01T00:00:00Z", "quote": "words"}
        }),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body.to_string().contains("tier"), "{body}");

    // Fast-glance claim in, then human review supersedes at tier2.
    let (s, claim) = put(
        &app,
        &token,
        json!({
            "color": "Claim",
            "payload": {"claim_id": "c1", "entity_id": "NVDA", "direction": "positive",
                        "tier": "tier1_onnx", "known_at": "2026-12-01T00:00:00Z",
                        "quote": "secret words", "extractor": "finbert"}
        }),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{claim}");
    let claim_id = claim["id"].as_str().unwrap().to_string();

    let (s, reviewed) = put(
        &app,
        &token,
        json!({
            "color": "Claim",
            "payload": {"claim_id": "c1", "entity_id": "NVDA", "direction": "positive",
                        "tier": "tier2_llm", "known_at": "2026-12-03T00:00:00Z"},
            "producer": {"kind": "human", "tier_raise_by": "li"},
            "supersedes": claim_id
        }),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{reviewed}");

    // Point-in-time: as_of before review sees only tier1 claim.
    let (s, body) = call(
        &app,
        "GET",
        "/api/v1/token-lake/tokens?color=Claim&as_of=2026-12-02T00:00:00Z",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(body["count"], json!(1), "{body}");
    assert_eq!(body["items"][0]["tier"], json!("tier1_onnx"));

    // Reconstructed rows excluded from as_of unless requested.
    let (s, _) = put(
        &app,
        &token,
        json!({
            "color": "Claim",
            "payload": {"claim_id": "c2", "tier": "tier0_lexicon",
                        "known_at": "2026-11-01T00:00:00Z", "reconstructed": true}
        }),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    let (_, body) = call(
        &app,
        "GET",
        "/api/v1/token-lake/tokens?color=Claim&as_of=2026-12-02T00:00:00Z",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(body["count"], json!(1), "{body}");
    let (_, body) = call(&app, "GET",
        "/api/v1/token-lake/tokens?color=Claim&as_of=2026-12-02T00:00:00Z&include_reconstructed=true",
        Some(&token), None).await;
    assert_eq!(body["count"], json!(2), "{body}");

    // Lineage follows supersedes.
    let reviewed_id = reviewed["id"].as_str().unwrap();
    let (s, body) = call(
        &app,
        "GET",
        &format!("/api/v1/token-lake/tokens/{reviewed_id}/lineage"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(body["tokens"].as_array().unwrap().len(), 2, "{body}");
    assert!(
        body["links"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["rel"] == "supersedes"),
        "{body}"
    );

    // Append-only at the DB layer.
    let err = raxor_server::db::execute(
        &state.pool,
        "UPDATE lake_tokens SET tier = 'tier2_llm' WHERE id = ?",
        &[json!(claim_id)],
    )
    .await;
    assert!(err.is_err(), "update must be blocked by trigger");
    let err = raxor_server::db::execute(
        &state.pool,
        "DELETE FROM lake_tokens WHERE id = ?",
        &[json!(claim_id)],
    )
    .await;
    assert!(err.is_err(), "delete must be blocked by trigger");
}

#[tokio::test]
async fn lake_export_jsonl_csv_qlib_with_manifest() {
    let (app, token, _state) = setup(true).await;
    let (s, claim) = put(
        &app,
        &token,
        json!({
            "color": "Claim",
            "payload": {"claim_id": "c1", "entity_id": "NVDA", "tier": "tier2_llm",
                        "known_at": "2026-12-01T00:00:00Z", "quote": "secret words"},
            "producer": {"kind": "human", "tier_raise_by": "li"}
        }),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{claim}");
    let claim_id = claim["id"].as_str().unwrap().to_string();

    // Feature linked to tier2 claim may carry tier2; exceeding
    // the linked tier is blocked (checked in pure tests too).
    let (s, feature) = put(
        &app,
        &token,
        json!({
            "color": "FeatureRow",
            "payload": {"entity_id": "NVDA", "ticker": "NVDA", "feature": "sent",
                        "as_of": "2026-12-02", "value": 0.5, "tier": "tier2_llm",
                        "known_at": "2026-12-02T00:00:00Z",
                        "derivation": {"workflow_revision": "rev-1"}},
            "links": [{"to_id": claim_id, "rel": "derived_from"}]
        }),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{feature}");

    let (s, body) = call(
        &app,
        "POST",
        "/api/v1/token-lake/export",
        Some(&token),
        Some(json!({"format": "jsonl", "color": "Claim"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(
        !body["content"].as_str().unwrap().contains("secret words"),
        "{body}"
    );
    assert_eq!(body["manifest"]["row_count"], json!(1));
    assert!(body["manifest"]["format_label"]
        .as_str()
        .unwrap()
        .contains("parquet not produced"));
    assert!(body["manifest"]["redaction"]
        .as_str()
        .unwrap()
        .contains("best-effort"));

    let (s, body) = call(
        &app,
        "POST",
        "/api/v1/token-lake/export",
        Some(&token),
        Some(json!({"format": "qlib", "as_of": "2026-12-03", "tier_filter": "tier2_llm"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let content = body["content"].as_str().unwrap();
    assert!(
        content.starts_with("datetime,instrument,$narr_sent"),
        "{content}"
    );
    assert!(content.contains("2026-12-02,NVDA,0.5"), "{content}");
    assert_eq!(body["manifest"]["workflow_revisions"], json!(["rev-1"]));

    let (s, body) = call(
        &app,
        "POST",
        "/api/v1/token-lake/export",
        Some(&token),
        Some(json!({"format": "parquet"})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn lake_handlers_produce_and_query_from_workflow() {
    let (app, token, _state) = setup(true).await;
    let src = "\
workflow extract_and_store {
  seq {
    step make = handler builtin.map(set = {claim_id: \"c9\", entity_id: \"MSFT\", tier: \"tier1_onnx\", known_at: \"2026-12-01T00:00:00Z\"})
      effects [pure];
    step store = handler raxor.lake_put(color = \"Claim\")
      ensures exists(output.token_id)
      effects [local_idempotent];
    step read_back = handler raxor.lake_query(color = \"Claim\", as_of = \"2026-12-02T00:00:00Z\")
      ensures output.count > 0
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
    let template_id = body["template_id"].as_str().unwrap().to_string();
    let run_id = launch(&app, &token, &template_id, json!({}), "lake1").await;
    let done = wait_status(&app, &token, &run_id, &["completed"]).await;
    let end = done["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["place_key"] == "done" && t["state"] == "active")
        .unwrap();
    assert_eq!(end["payload_json"]["count"], json!(1), "{done}");
    // Producer provenance recorded on the token.
    let (_, body) = call(
        &app,
        "GET",
        "/api/v1/token-lake/tokens?color=Claim",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        body["items"][0]["producer"]["kind"],
        json!("workflow_transition")
    );
    assert_eq!(body["items"][0]["producer"]["transition"], json!("store"));
}

#[tokio::test]
async fn subworkflow_dispatch_nested_output_and_cycle() {
    let (app, token, state) = setup(true).await;
    let child_src = "\
workflow child_greet {
  param name: string required;
  seq {
    step greet = handler builtin.map(set = {greeting: params.name})
      effects [pure];
  }
}
";
    let (s, body) = call(
        &app,
        "POST",
        "/api/v1/workflows/dsl/publish",
        Some(&token),
        Some(json!({"source": child_src, "name": "child_greet"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");

    let parent_src = "\
workflow parent_greet {
  param name: string required;
  seq {
    step call_child = subworkflow child_greet(name = params.name)
      ensures exists(output.greeting)
      effects [external_non_idempotent];
  }
}
";
    let (s, body) = call(
        &app,
        "POST",
        "/api/v1/workflows/dsl/publish",
        Some(&token),
        Some(json!({"source": parent_src, "name": "parent_greet"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let parent_id = body["template_id"].as_str().unwrap().to_string();
    let run_id = launch(&app, &token, &parent_id, json!({"name": "li"}), "sub1").await;
    let done = wait_status(&app, &token, &run_id, &["completed"]).await;
    let end = done["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["place_key"] == "done" && t["state"] == "active")
        .unwrap();
    assert_eq!(end["payload_json"]["greeting"], json!("li"), "{done}");
    assert_eq!(
        end["payload_json"]["_subworkflow"]["depth"],
        json!(1),
        "{done}"
    );
    let ev = events(&state, &run_id).await;
    assert!(
        ev.iter().any(|e| e["kind"] == "SubworkflowDispatched"),
        "{ev:?}"
    );
    // Child run linked to parent.
    let child_run_id = end["payload_json"]["_subworkflow"]["child_run_id"]
        .as_str()
        .unwrap()
        .to_string();
    let (s, child) = call(
        &app,
        "GET",
        &format!("/api/v1/workflow-runs/{child_run_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{child}");
    assert_eq!(child["parent_run_id"], json!(run_id));
    assert_eq!(child["subworkflow_depth"], json!(1));

    // Self-dispatch is a cycle, routed as typed failure.
    let self_src = "\
workflow self_call {
  seq {
    step again = subworkflow self_call()
      effects [external_non_idempotent];
  }
}
";
    let (s, body) = call(
        &app,
        "POST",
        "/api/v1/workflows/dsl/publish",
        Some(&token),
        Some(json!({"source": self_src, "name": "self_call"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let self_id = body["template_id"].as_str().unwrap().to_string();
    let run_id = launch(&app, &token, &self_id, json!({}), "sub2").await;
    let done = wait_status(&app, &token, &run_id, &["failed"]).await;
    let exec = &done["transition_executions"].as_array().unwrap()[0];
    assert_eq!(exec["error_class"], json!("subworkflow_cycle"), "{done}");
}

#[tokio::test]
async fn subworkflow_child_failure_and_depth_cap() {
    let (app, token, _state) = setup(true).await;
    // Child that fails: validate a missing pointer.
    let child_src = "\
workflow failing_child {
  seq {
    step check = handler builtin.validate(required_pointers = [\"/params/nope\"])
      effects [pure];
  }
}
";
    let (s, _) = call(
        &app,
        "POST",
        "/api/v1/workflows/dsl/publish",
        Some(&token),
        Some(json!({"source": child_src, "name": "failing_child"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    let parent_src = "\
workflow parent_of_failing {
  net {
    place start start;
    place done end;
    place quarantined end;
    transition call_child = subworkflow failing_child()
      effects [external_non_idempotent]
      on_error quarantined;
    arc start -> call_child;
    arc call_child -> done;
  }
}
";
    let (s, body) = call(
        &app,
        "POST",
        "/api/v1/workflows/dsl/publish",
        Some(&token),
        Some(json!({"source": parent_src, "name": "parent_of_failing"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let parent_id = body["template_id"].as_str().unwrap().to_string();
    let run_id = launch(&app, &token, &parent_id, json!({}), "sub3").await;
    let done = wait_status(&app, &token, &run_id, &["completed", "failed"]).await;
    assert!(
        done["tokens"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["place_key"] == "quarantined" && t["state"] == "active"),
        "{done}"
    );
    let exec = &done["transition_executions"].as_array().unwrap()[0];
    assert_eq!(exec["error_class"], json!("subworkflow_failed"), "{done}");

    // Depth cap: chain d0 -> d1 -> ... -> d5; dispatch at depth 4
    // is refused.
    for i in (0..=5).rev() {
        let src = if i == 5 {
            format!("workflow chain{i} {{\n  seq {{\n    step leaf = handler builtin.map() effects [pure];\n  }}\n}}\n")
        } else {
            format!("workflow chain{i} {{\n  seq {{\n    step next = subworkflow chain{}() effects [external_non_idempotent];\n  }}\n}}\n", i + 1)
        };
        let (s, body) = call(
            &app,
            "POST",
            "/api/v1/workflows/dsl/publish",
            Some(&token),
            Some(json!({"source": src, "name": format!("chain{i}")})),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        if i == 0 {
            let top_id = body["template_id"].as_str().unwrap().to_string();
            let run_id = launch(&app, &token, &top_id, json!({}), "sub4").await;
            let done = wait_status(&app, &token, &run_id, &["failed"]).await;
            assert_eq!(done["status"], json!("failed"), "{done}");
        }
    }
}

#[tokio::test]
async fn subworkflow_cancel_propagates_to_child() {
    let (app, token, state) = setup(true).await;
    let child_src = "\
workflow slow_child {
  seq {
    step wait_step = handler builtin.map() delay 8000 effects [pure];
  }
}
";
    let (s, _) = call(
        &app,
        "POST",
        "/api/v1/workflows/dsl/publish",
        Some(&token),
        Some(json!({"source": child_src, "name": "slow_child"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    let parent_src = "\
workflow parent_of_slow {
  seq {
    step call_child = subworkflow slow_child()
      effects [external_non_idempotent];
  }
}
";
    let (s, body) = call(
        &app,
        "POST",
        "/api/v1/workflows/dsl/publish",
        Some(&token),
        Some(json!({"source": parent_src, "name": "parent_of_slow"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let parent_id = body["template_id"].as_str().unwrap().to_string();
    let run_id = launch(&app, &token, &parent_id, json!({}), "sub5").await;
    // Wait until the child is dispatched, then cancel the parent.
    let mut child_run_id = String::new();
    for _ in 0..100 {
        let ev = events(&state, &run_id).await;
        if let Some(e) = ev.iter().find(|e| e["kind"] == "SubworkflowDispatched") {
            child_run_id = e["payload_json"]["child_run_id"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(!child_run_id.is_empty(), "child never dispatched");
    let (s, _) = call(
        &app,
        "POST",
        &format!("/api/v1/workflow-runs/{run_id}/cancel"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let done = wait_status(&app, &token, &run_id, &["cancelled"]).await;
    assert_eq!(done["status"], json!("cancelled"));
    let child = wait_status(
        &app,
        &token,
        &child_run_id,
        &["cancelled", "cancel_requested"],
    )
    .await;
    assert!(
        ["cancelled", "cancel_requested"].contains(&child["status"].as_str().unwrap_or("")),
        "{child}"
    );
}
