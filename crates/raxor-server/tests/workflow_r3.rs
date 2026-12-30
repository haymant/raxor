//! RSI R3 acceptance: enhancement diff + equivalence/held-out
//! publish gate (revision of target, never a new template),
//! pattern mining with stats + opt-in proposal (never
//! auto-publish), outcome feedback signals from failed/edited
//! runs, and script-handler adaptation (heredoc -> adapted draft
//! in local repo, tested, commit/pin only on explicit confirm,
//! never pushed).
use axum::{
    body::Body,
    http::{Request, StatusCode},
    Router,
};
use raxor_server::{build_state, config::Config, router, AppState};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tower::ServiceExt;

async fn setup() -> (Router, String, AppState, PathBuf) {
    let dir = std::env::temp_dir().join(format!("raxor-r3-{}", raxor_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = Config {
        database_url: format!("sqlite://{}/test.db", dir.display()),
        lake_dir: dir.join("lake"),
        admin_api_key: None,
        bootstrap_keys_env: None,
        public_origin: None,
        bind: "127.0.0.1:0".into(),
        fake_agent_bin: std::env::var("RAXOR_FAKE_AGENT_BIN").unwrap_or_else(|_| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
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
    app: &Router,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"));
    if method == "POST" {
        req = req.header("idempotency-key", raxor_core::new_id());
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
    let bytes = axum::body::to_bytes(res.into_body(), 8 << 20)
        .await
        .unwrap();
    let v: Value =
        serde_json::from_slice(&bytes).unwrap_or(json!({"raw": String::from_utf8_lossy(&bytes)}));
    (status, v)
}

fn map_definition(text: &str) -> Value {
    json!({
        "schema_version": "raxor.workflow-template.v1",
        "params": [{"name": "prompt", "type": "string", "required": false,
                    "default": "What is the answer?"}],
        "places": [{"key": "start", "is_start": true},
                   {"key": "done", "is_end": true}],
        "transitions": [{"key": "map", "handler_key": "builtin.map",
                         "args": {"set": {"text": text}}}],
        "arcs": [{"from": "start", "to": "map"},
                 {"from": "map", "to": "done"}],
    })
}

async fn conversation(
    app: &Router,
    token: &str,
    prompt: &str,
    answer: &str,
    parts: Value,
) -> String {
    let (s, conv) = call(
        app,
        "POST",
        "/api/v1/conversations",
        token,
        Some(json!({"title": "r3"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{conv}");
    let conv_id = conv["id"].as_str().unwrap().to_string();
    for (id, role, seq, text, parts) in [
        ("m1", "user", 1, prompt, json!([])),
        ("m2", "assistant", 2, answer, parts),
    ] {
        let (s, row) = call(
            app,
            "POST",
            "/api/v1/messages",
            token,
            Some(json!({
                "id": format!("{conv_id}-{id}"), "conversation_id": conv_id,
                "role": role, "sequence": seq,
                "content_json": {"text": text},
                "parts_json": parts, "branch_id": "main",
            })),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{row}");
    }
    conv_id
}

async fn autonomous(app: &Router, token: &str, proposal_id: &str, body: Value) -> Value {
    let (s, record) = call(
        app,
        "POST",
        &format!("/api/v1/workflow-proposals/{proposal_id}/autonomous-convert"),
        token,
        Some(body),
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{record}");
    let id = record["id"].as_str().unwrap().to_string();
    for _ in 0..900 {
        let (s, record) = call(
            app,
            "GET",
            &format!("/api/v1/workflow-autonomous-conversions/{id}"),
            token,
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{record}");
        if matches!(
            record["status"].as_str(),
            Some("published" | "verified" | "failed" | "inconclusive")
        ) {
            return record;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("autonomous conversion {id} never settled");
}

async fn published_template(app: &Router, token: &str, text: &str) -> Value {
    let (s, template) = call(
        app,
        "POST",
        "/api/v1/workflow-templates",
        token,
        Some(json!({
            "name": "Answer workflow", "definition": map_definition(text),
            "publish": true,
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{template}");
    template
}

#[tokio::test]
async fn enhancement_diff_gate_and_held_out_publish_as_revision() {
    let (app, token, _state, _dir) = setup().await;
    let template = published_template(&app, &token, "Answer: 41").await;
    let template_id = template["id"].as_str().unwrap().to_string();
    let conv = conversation(&app, &token, "What is the answer?", "Answer: 42", json!([])).await;

    // Convert against existing: diff, not a new template.
    let (s, proposal) = call(
        &app,
        "POST",
        &format!("/api/v1/workflow-templates/{template_id}/enhance"),
        &token,
        Some(json!({
            "conversation_id": conv,
            "scope": {"kind": "prompt_unit", "message_id": format!("{conv}-m1")},
            "llm_draft": {
                "definition": map_definition("Answer: 42"),
                "transition_provenance": [{"transition_key": "map", "source_refs": []}],
            },
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{proposal}");
    assert_eq!(proposal["proposal_kind"], "enhancement");
    assert_eq!(proposal["target_template_id"], json!(template_id));
    assert_eq!(proposal["diff"]["identical"], json!(false), "{proposal}");
    assert_eq!(proposal["diff"]["counts"]["transitions"], json!(1));
    assert_eq!(
        proposal["publish_gate"]["requires_held_out_variants"],
        json!(true)
    );
    let proposal_id = proposal["id"].as_str().unwrap().to_string();

    // Manual publish without equivalence evidence is refused.
    let (s, refused) = call(
        &app,
        "POST",
        &format!("/api/v1/workflow-proposals/{proposal_id}/publish"),
        &token,
        Some(json!({"acknowledge_review_flags": true})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{refused}");
    assert!(
        refused.to_string().contains("equivalence evidence"),
        "{refused}"
    );

    // Autonomous without held-out variants is refused up front.
    let (s, refused) = call(
        &app,
        "POST",
        &format!("/api/v1/workflow-proposals/{proposal_id}/autonomous-convert"),
        &token,
        Some(json!({"acknowledge_review_flags": true})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{refused}");
    assert!(
        refused.to_string().contains("held_out_variants"),
        "{refused}"
    );

    // With a held-out variant that passes: publishes as revision 2
    // of the SAME template, evidence incl. held-out in provenance.
    let record = autonomous(
        &app,
        &token,
        &proposal_id,
        json!({
            "acknowledge_review_flags": true,
            "held_out_variants": [{
                "name": "different-prompt",
                "params": {"prompt": "Answer differently phrased?"},
                "expected_text": "Answer: 42",
            }],
        }),
    )
    .await;
    assert_eq!(record["status"], "published", "{record}");
    assert_eq!(record["evidence"]["held_out_pass"], json!(true), "{record}");
    assert_eq!(
        record["evidence"]["held_out_variants"][0]["verdict"],
        "pass"
    );
    assert_eq!(record["workflow_template_id"], json!(template_id));
    let provenance = &record["result"]["proposal"]["revision"]["provenance_json"];
    assert_eq!(provenance["proposal_kind"], "enhancement", "{record}");
    assert_eq!(
        provenance["enhancement"]["equivalence_evidence"]["held_out_pass"],
        json!(true)
    );
    // Still one template, now with 2 revisions.
    let (s, after) = call(
        &app,
        "GET",
        &format!("/api/v1/workflow-templates/{template_id}"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{after}");
    assert_eq!(after["revisions"].as_array().unwrap().len(), 2, "{after}");
    assert_eq!(after["latest_published_revision"]["revision"], json!(2));
}

#[tokio::test]
async fn held_out_variant_failure_blocks_publish_and_feeds_signal() {
    let (app, token, _state, _dir) = setup().await;
    let template = published_template(&app, &token, "Answer: 41").await;
    let template_id = template["id"].as_str().unwrap().to_string();
    let conv = conversation(&app, &token, "What is the answer?", "Answer: 42", json!([])).await;
    let (s, proposal) = call(
        &app,
        "POST",
        &format!("/api/v1/workflow-templates/{template_id}/enhance"),
        &token,
        Some(json!({
            "conversation_id": conv,
            "scope": {"kind": "prompt_unit", "message_id": format!("{conv}-m1")},
            "llm_draft": {
                "definition": map_definition("Answer: 42"),
                "transition_provenance": [{"transition_key": "map", "source_refs": []}],
            },
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{proposal}");
    let proposal_id = proposal["id"].as_str().unwrap().to_string();
    // Primary input passes, held-out expectation does not: the
    // constant workflow is exposed as not generalising.
    let record = autonomous(
        &app,
        &token,
        &proposal_id,
        json!({
            "acknowledge_review_flags": true,
            "max_iterations": 0,
            "held_out_variants": [{
                "name": "other-question",
                "params": {"prompt": "What is 6*7?"},
                "expected_text": "42 exactly",
            }],
        }),
    )
    .await;
    assert_eq!(record["status"], "failed", "{record}");
    assert_eq!(record["evidence"]["held_out_pass"], json!(false));
    let (s, after) = call(
        &app,
        "GET",
        &format!("/api/v1/workflow-proposals/{proposal_id}"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(after["status"], "validated", "{after}");
    // Outcome feedback: the failed autonomous conversion is a signal.
    let (s, collected) = call(
        &app,
        "POST",
        "/api/v1/workflow-outcome-signals/collect",
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{collected}");
    let (s, signals) = call(
        &app,
        "GET",
        &format!("/api/v1/workflow-outcome-signals?proposal_id={proposal_id}"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{signals}");
    assert!(
        signals["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|sig| sig["kind"] == "autonomous_failed"),
        "{signals}"
    );
}

#[tokio::test]
async fn pattern_mining_stats_and_opt_in_proposal_never_auto_publishes() {
    let (app, token, _state, _dir) = setup().await;
    let tool_parts = |edit_error: bool| {
        json!([
            {"type": "tool-call", "toolCallId": "t1", "toolName": "grep",
             "args": {}, "result": {"matches": 3}},
            {"type": "tool-call", "toolCallId": "t2", "toolName": "read",
             "args": {}, "result": {"text": "x"}},
            {"type": "tool-call", "toolCallId": "t3", "toolName": "edit",
             "args": {}, "result": {"ok": true}, "isError": edit_error},
            {"type": "text", "text": "done"},
        ])
    };
    for edit_error in [false, true, false] {
        conversation(&app, &token, "fix it", "done", tool_parts(edit_error)).await;
    }
    let (s, mined) = call(
        &app,
        "POST",
        "/api/v1/workflow-patterns/mine",
        &token,
        Some(json!({"min_frequency": 2})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{mined}");
    let items = mined["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{mined}");
    let candidate = &items[0];
    assert_eq!(candidate["sequence"], json!(["grep", "read", "edit"]));
    assert_eq!(candidate["stats"]["occurrences"], json!(3));
    assert_eq!(candidate["stats"]["conversations"], json!(3));
    assert_eq!(candidate["stats"]["step_outcomes"]["failures"], json!(1));
    assert_eq!(candidate["auto_publish"], json!(false));
    assert_eq!(candidate["status"], "proposed");
    // Mining created no template.
    let (s, templates) = call(&app, "GET", "/api/v1/workflow-templates", &token, None).await;
    assert_eq!(s, StatusCode::OK);
    let mine: Vec<&Value> = templates["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["owner_id"] != "system")
        .collect();
    assert!(mine.is_empty(), "{templates}");

    // Opt-in conversion to a proposal; still not published.
    let candidate_id = candidate["id"].as_str().unwrap().to_string();
    let (s, proposal) = call(
        &app,
        "POST",
        &format!("/api/v1/workflow-patterns/{candidate_id}/propose"),
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{proposal}");
    assert_eq!(proposal["proposal_kind"], "pattern");
    assert_eq!(proposal["status"], "validated");
    assert_eq!(proposal["pattern_candidate_id"], json!(candidate_id));
    assert!(proposal["workflow_template_id"].is_null(), "{proposal}");
    // Re-propose is idempotent; candidate is converted.
    let (s, again) = call(
        &app,
        "POST",
        &format!("/api/v1/workflow-patterns/{candidate_id}/propose"),
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{again}");
    assert_eq!(again["id"], proposal["id"]);
    let (s, patterns) = call(
        &app,
        "GET",
        "/api/v1/workflow-patterns?status=converted",
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(patterns["items"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn outcome_signals_from_failed_and_edited_runs() {
    let (app, token, state, _dir) = setup().await;
    let template = published_template(&app, &token, "Answer: 42").await;
    let template_id = template["id"].as_str().unwrap().to_string();
    let revision_id = template["latest_published_revision"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let conv = conversation(&app, &token, "q", "a", json!([])).await;
    // Seed a failed live run + failed transition directly (the
    // worker path is covered elsewhere; signals read the ledger).
    let owner_id = {
        let rows = raxor_server::db::fetch_all(
            &state.pool,
            "SELECT owner_id FROM workflow_templates WHERE id = ?",
            &[json!(template_id)],
        )
        .await
        .unwrap();
        rows[0]["owner_id"].as_str().unwrap().to_string()
    };
    let run_id = raxor_core::new_id();
    raxor_server::db::execute(
        &state.pool,
        "INSERT INTO workflow_runs (id, owner_id, conversation_id, \
         workflow_template_id, workflow_template_revision_id, \
         template_revision, template_hash, status, params_json, \
         failure_json, mode, created_at) \
         VALUES (?,?,?,?,?,1,'hash','failed','{}',?,'live',?)",
        &[
            json!(run_id),
            json!(owner_id),
            json!(conv),
            json!(template_id),
            json!(revision_id),
            json!(json!({"message": "boom"}).to_string()),
            json!("2026-12-26T00:00:00Z"),
        ],
    )
    .await
    .unwrap();
    raxor_server::db::execute(
        &state.pool,
        "INSERT INTO transition_executions (id, workflow_run_id, \
         transition_key, token_binding_key, status, handler_key, \
         error_class, created_at) VALUES (?,?, 'map', 'b1', 'failed', \
         'builtin.map', 'handler_error', ?)",
        &[
            json!(raxor_core::new_id()),
            json!(run_id),
            json!("2026-12-26T00:00:00Z"),
        ],
    )
    .await
    .unwrap();
    // Edit after run: publish revision 2.
    let (s, revision) = call(
        &app,
        "POST",
        &format!("/api/v1/workflow-templates/{template_id}/revisions"),
        &token,
        Some(json!({"definition": map_definition("Answer: 43"), "publish": true})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{revision}");

    let (s, collected) = call(
        &app,
        "POST",
        "/api/v1/workflow-outcome-signals/collect",
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{collected}");
    let (s, signals) = call(
        &app,
        "GET",
        &format!("/api/v1/workflow-outcome-signals?workflow_template_id={template_id}"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{signals}");
    let kinds: Vec<&str> = signals["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|sig| sig["kind"].as_str().unwrap())
        .collect();
    assert!(kinds.contains(&"run_failed"), "{signals}");
    assert!(kinds.contains(&"transition_failed"), "{signals}");
    assert!(kinds.contains(&"edited_after_run"), "{signals}");
    // Re-collect is idempotent (no duplicate signals).
    let before = signals["items"].as_array().unwrap().len();
    let _ = call(
        &app,
        "POST",
        "/api/v1/workflow-outcome-signals/collect",
        &token,
        Some(json!({})),
    )
    .await;
    let (_, signals) = call(
        &app,
        "GET",
        &format!("/api/v1/workflow-outcome-signals?workflow_template_id={template_id}"),
        &token,
        None,
    )
    .await;
    assert_eq!(signals["items"].as_array().unwrap().len(), before);
    // Acknowledge + resolve triage.
    let signal_id = signals["items"][0]["id"].as_str().unwrap().to_string();
    let (s, ack) = call(
        &app,
        "POST",
        &format!("/api/v1/workflow-outcome-signals/{signal_id}/acknowledge"),
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{ack}");
    assert_eq!(ack["status"], "acknowledged");
}

#[tokio::test]
async fn script_adaptation_draft_test_and_explicit_commit_pin() {
    let (app, token, _state, dir) = setup().await;
    // Heredoc python script adapted to the envelope contract.
    let (s, adaptation) = call(
        &app,
        "POST",
        "/api/v1/script-handler-adaptations",
        &token,
        Some(json!({
            "command": "python3 - <<'PY'\nprint('hello ' + raxor_input.get('name', 'world'))\nPY",
            "namespace": "local.adapted",
            "name": "greet",
            "test_input": {"name": "raxor"},
            "expected_text": "hello raxor",
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{adaptation}");
    assert_eq!(adaptation["language"], "python");
    assert_eq!(adaptation["status"], "tested", "{adaptation}");
    assert_eq!(adaptation["test_result"]["passed"], json!(true));
    assert_eq!(
        adaptation["test_result"]["output"]["text"],
        json!("hello raxor")
    );
    assert_eq!(adaptation["committed"], json!(false));
    assert_eq!(adaptation["pinned"], json!(false));
    assert_eq!(adaptation["pushed"], json!(false));
    assert!(adaptation["adapted_source"]
        .as_str()
        .unwrap()
        .contains("raxor_envelope"));
    let adaptation_id = adaptation["id"].as_str().unwrap().to_string();
    let handler_key = adaptation["handler_key"].as_str().unwrap().to_string();

    // Not yet a registered handler (draft only, no pin).
    let (s, handlers) = call(&app, "GET", "/api/v1/workflow-handlers", &token, None).await;
    assert_eq!(s, StatusCode::OK, "{handlers}");
    assert!(
        !handlers.to_string().contains(&handler_key),
        "draft handler must not be registered before commit-pin: {handlers}"
    );

    // Commit-pin without confirm is refused.
    let (s, refused) = call(
        &app,
        "POST",
        &format!("/api/v1/script-handler-adaptations/{adaptation_id}/commit-pin"),
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{refused}");

    // Explicit confirm: commits into local repo, pins, no push.
    let (s, committed) = call(
        &app,
        "POST",
        &format!("/api/v1/script-handler-adaptations/{adaptation_id}/commit-pin"),
        &token,
        Some(json!({"confirm": true})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{committed}");
    assert_eq!(committed["status"], "committed");
    assert_eq!(committed["committed"], json!(true));
    assert_eq!(committed["pinned"], json!(true), "{committed}");
    assert_eq!(committed["pushed"], json!(false));
    assert!(committed["commit_sha"].as_str().unwrap().len() >= 7);
    assert_eq!(committed["pin"]["handler_key"], json!(handler_key));
    // Now registered/current in the local registry.
    let (s, handlers) = call(&app, "GET", "/api/v1/workflow-handlers", &token, None).await;
    assert_eq!(s, StatusCode::OK);
    assert!(
        handlers.to_string().contains(&handler_key),
        "pinned handler should be registered: {handlers}"
    );
    // The local repo has no remote push configured by this flow.
    let git_config =
        std::fs::read_to_string(dir.join("lake/handlers-repo/.git/config")).unwrap_or_default();
    assert!(!git_config.contains("[remote"), "{git_config}");
}

#[tokio::test]
async fn script_adaptation_bash_and_failed_test_gate() {
    let (app, token, _state, _dir) = setup().await;
    let (s, adaptation) = call(
        &app,
        "POST",
        "/api/v1/script-handler-adaptations",
        &token,
        Some(json!({
            "command": "bash -c 'echo \"hi $RAXOR_TEXT\"'",
            "namespace": "local.adapted",
            "name": "hi",
            "test_input": {"text": "there"},
            "expected_text": "hi there",
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{adaptation}");
    assert_eq!(adaptation["language"], "bash");
    assert_eq!(adaptation["status"], "tested", "{adaptation}");

    // A failing contract test blocks commit-pin without force.
    let (s, bad) = call(
        &app,
        "POST",
        "/api/v1/script-handler-adaptations",
        &token,
        Some(json!({
            "source": "raise SystemExit('nope')",
            "language": "python",
            "namespace": "local.adapted",
            "name": "broken",
            "test_input": {},
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{bad}");
    assert_eq!(bad["status"], "test_failed", "{bad}");
    let bad_id = bad["id"].as_str().unwrap().to_string();
    let (s, refused) = call(
        &app,
        "POST",
        &format!("/api/v1/script-handler-adaptations/{bad_id}/commit-pin"),
        &token,
        Some(json!({"confirm": true})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{refused}");
}
