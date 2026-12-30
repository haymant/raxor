//! WORKFLOW-ADR §15.13 conversion acceptance: explicit source
//! scope + hash persisted, deterministic compiler (tool calls ->
//! transitions with provenance, prompt -> params, reasoning/final
//! accounted), untrusted LLM-draft validation, per-transition
//! side-effect classification pre-publish, validation errors
//! listed, explicit publish -> immutable revision, proposal never
//! executable, definition lifecycle events.
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use raxor_server::{build_state, config::Config, router, AppState};
use serde_json::{json, Value};
use tower::ServiceExt;

async fn setup(enabled: bool) -> (axum::Router, String, AppState) {
    let dir = std::env::temp_dir().join(format!("raxor-wfc-{}", raxor_core::new_id()));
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
    let bytes = axum::body::to_bytes(res.into_body(), 8 << 20)
        .await
        .unwrap();
    let v: Value =
        serde_json::from_slice(&bytes).unwrap_or(json!({"raw": String::from_utf8_lossy(&bytes)}));
    (status, v)
}

#[allow(clippy::too_many_arguments)]
async fn seed_message(
    app: &axum::Router,
    token: &str,
    conv: &str,
    id: &str,
    role: &str,
    sequence: i64,
    text: &str,
    parts: Value,
    branch: Option<&str>,
) {
    let (s, row) = call(
        app,
        "POST",
        "/api/v1/messages",
        token,
        Some(json!({
            "id": id, "conversation_id": conv, "role": role,
            "sequence": sequence, "content_json": {"text": text},
            "parts_json": parts, "branch_id": branch,
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{row}");
}

/// Conversation: prompt unit m1+m2 (reasoning, read, shell+secret,
/// unknown tool, final text), a second unit m3+m4, and a forked
/// branch message m5 that must never leak into main scopes.
async fn seeded(app: &axum::Router, token: &str) -> String {
    let (s, conv) = call(
        app,
        "POST",
        "/api/v1/conversations",
        token,
        Some(json!({"title": "convert me"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{conv}");
    let conv = conv["id"].as_str().unwrap().to_string();
    seed_message(
        app,
        token,
        &conv,
        "m1",
        "user",
        1,
        "Fix the failing test",
        json!([]),
        Some("main"),
    )
    .await;
    seed_message(
        app,
        token,
        &conv,
        "m2",
        "assistant",
        2,
        "Done",
        json!([
            {"type": "reasoning", "text": "look first"},
            {"type": "tool-call", "toolCallId": "tc1", "toolName": "read_file",
             "args": {"path": "src/lib.rs"}},
            {"type": "tool-call", "toolCallId": "tc2", "toolName": "shell_exec",
             "args": {"cmd": "cargo test", "api_key": "sk-secret"}},
            {"type": "tool-call", "toolCallId": "tc3", "toolName": "frobnicate",
             "args": {}},
            {"type": "text", "text": "Done, tests pass"},
        ]),
        Some("main"),
    )
    .await;
    seed_message(
        app,
        token,
        &conv,
        "m3",
        "user",
        3,
        "Now write docs",
        json!([]),
        Some("main"),
    )
    .await;
    seed_message(
        app,
        token,
        &conv,
        "m4",
        "assistant",
        4,
        "Docs written",
        json!([{"type": "text", "text": "Docs written"}]),
        Some("main"),
    )
    .await;
    seed_message(
        app,
        token,
        &conv,
        "m5",
        "assistant",
        5,
        "Fork reply",
        json!([{"type": "tool-call", "toolCallId": "tc9",
                "toolName": "delete_file", "args": {"path": "x"}}]),
        Some("fork-1"),
    )
    .await;
    conv
}

#[tokio::test]
async fn flag_off_proposals_404() {
    let (app, token, _state) = setup(false).await;
    for (method, uri) in [
        ("GET", "/api/v1/workflow-proposals"),
        ("POST", "/api/v1/workflow-proposals"),
        ("GET", "/api/v1/workflow-proposals/x"),
        ("POST", "/api/v1/workflow-proposals/x/revise"),
        ("POST", "/api/v1/workflow-proposals/x/publish"),
    ] {
        let (s, _) = call(&app, method, uri, &token, Some(json!({}))).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{method} {uri}");
    }
}

#[tokio::test]
async fn prompt_unit_proposal_review_publish_never_executable() {
    let (app, token, _state) = setup(true).await;
    let conv = seeded(&app, &token).await;
    let (s, proposal) = call(
        &app,
        "POST",
        "/api/v1/workflow-proposals",
        &token,
        Some(json!({
            "conversation_id": conv, "name": "Fix tests",
            "scope": {"kind": "prompt_unit", "message_id": "m1"},
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{proposal}");
    assert_eq!(proposal["status"], json!("validated"));
    assert_eq!(proposal["executable"], json!(false));
    assert_eq!(proposal["source_kind"], json!("deterministic"));
    // Exact scope: first prompt unit only, fork/second unit excluded.
    assert_eq!(proposal["source_scope"]["message_ids"], json!(["m1", "m2"]));
    assert_eq!(proposal["source_scope"]["branch_id"], json!("main"));
    assert_eq!(proposal["source_hash"].as_str().unwrap().len(), 64);
    assert_eq!(
        proposal["source_scope"]["content_hash"],
        proposal["source_hash"]
    );
    let part_refs = proposal["source_scope"]["part_refs"].as_array().unwrap();
    assert_eq!(part_refs.len(), 5);
    assert_eq!(part_refs[1]["tool_call_id"], json!("tc1"));
    // Prompt -> param with source default; tools -> transitions.
    let def = &proposal["definition"];
    assert_eq!(def["params"][0]["name"], json!("prompt"));
    assert_eq!(def["params"][0]["default"], json!("Fix the failing test"));
    let keys: Vec<&str> = def["transitions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys, ["tool_1", "tool_2", "tool_3", "final_answer"]);
    assert!(!def.to_string().contains("sk-secret"));
    assert!(!def.to_string().contains("delete_file"));
    // Classifications shown pre-publish with policies/review flags.
    // Tool steps run via raxor.agent_task (external_non_idempotent):
    // classification is max(tool, handler), so the read-looking
    // tool is external / 1 attempt / no blind retry, with the
    // read-only tool signal kept as an annotation — the proposal
    // round-trips through llm_draft validation without a
    // self-inflicted effect_class_downgrade.
    let classes = proposal["classifications"].as_array().unwrap();
    assert_eq!(classes[0]["effect_class"], json!("external_non_idempotent"));
    assert_eq!(classes[0]["max_attempts"], json!(1));
    assert!(classes[0]["idempotency_policy"]
        .as_str()
        .is_some_and(|p| p.contains("no blind retry")));
    assert_eq!(
        classes[0]["annotations"][1]["tool_effect_class"],
        json!("local_idempotent")
    );
    assert_eq!(classes[0]["source_refs"][0]["tool_call_id"], json!("tc1"));
    assert_eq!(
        classes[0]["annotations"][0]["part_type"],
        json!("reasoning")
    );
    assert_eq!(classes[1]["effect_class"], json!("external_non_idempotent"));
    assert!(classes[1]["idempotency_policy"].is_string());
    assert_eq!(classes[2]["requires_user_review"], json!(true));
    assert!(classes[2]["idempotency_policy"]
        .as_str()
        .is_some_and(|p| p.contains("no blind retry")));
    assert_eq!(classes[3]["effect_class"], json!("pure"));
    assert!(proposal["executors"]
        .as_array()
        .unwrap()
        .contains(&json!("raxor.agent_task@1")));
    assert!(proposal["permissions"]
        .as_array()
        .unwrap()
        .contains(&json!("external_effects")));

    let proposal_id = proposal["id"].as_str().unwrap().to_string();
    // Proposal is never executable: no template exists for it (only
    // the seeded system example is listed) and a run naming the
    // proposal id 404s.
    let (s, templates) = call(&app, "GET", "/api/v1/workflow-templates", &token, None).await;
    assert_eq!(s, StatusCode::OK);
    let items = templates["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{templates}");
    assert_eq!(items[0]["id"], json!("latest-file-first-row"));
    let (s, _) = call_headers(
        &app,
        "POST",
        "/api/v1/workflow-runs",
        &token,
        Some(json!({
            "conversation_id": conv, "template_id": proposal_id,
            "params": {"prompt": "x"},
        })),
        &[("idempotency-key", "conv-never")],
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // Events: Proposed then Validated, sequenced.
    let (s, fetched) = call(
        &app,
        "GET",
        &format!("/api/v1/workflow-proposals/{proposal_id}"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{fetched}");
    let kinds: Vec<&str> = fetched["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        ["WorkflowDefinitionProposed", "WorkflowDefinitionValidated"]
    );

    // Publish requires acknowledging review flags first.
    let (s, body) = call(
        &app,
        "POST",
        &format!("/api/v1/workflow-proposals/{proposal_id}/publish"),
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{body}");
    let (s, published) = call(
        &app,
        "POST",
        &format!("/api/v1/workflow-proposals/{proposal_id}/publish"),
        &token,
        Some(json!({"acknowledge_review_flags": true})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{published}");
    assert_eq!(published["status"], json!("published"));
    assert_eq!(published["executable"], json!(false));
    assert_eq!(published["revision"]["status"], json!("published"));
    assert_eq!(
        published["revision"]["content_hash"],
        proposal["definition_hash"]
    );
    assert_eq!(
        published["revision"]["provenance_json"]["source"],
        json!("conversation_conversion")
    );
    assert_eq!(
        published["revision"]["provenance_json"]["source_hash"],
        proposal["source_hash"]
    );
    // Re-publish is idempotent; revise of published is 409.
    let (s, again) = call(
        &app,
        "POST",
        &format!("/api/v1/workflow-proposals/{proposal_id}/publish"),
        &token,
        Some(json!({"acknowledge_review_flags": true})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{again}");
    assert_eq!(
        again["workflow_template_revision_id"],
        published["workflow_template_revision_id"]
    );
    let (s, _) = call(
        &app,
        "POST",
        &format!("/api/v1/workflow-proposals/{proposal_id}/revise"),
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, fetched) = call(
        &app,
        "GET",
        &format!("/api/v1/workflow-proposals/{proposal_id}"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let kinds: Vec<&str> = fetched["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds.last().unwrap(), &"WorkflowDefinitionPublished");
}

#[tokio::test]
async fn branch_and_selected_scopes_are_exact() {
    let (app, token, _state) = setup(true).await;
    let conv = seeded(&app, &token).await;
    // Branch main: m1..m4, fork m5 excluded; two prompts -> params.
    let (s, proposal) = call(
        &app,
        "POST",
        "/api/v1/workflow-proposals",
        &token,
        Some(json!({
            "conversation_id": conv,
            "scope": {"kind": "branch", "branch_id": "main"},
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{proposal}");
    assert_eq!(
        proposal["source_scope"]["message_ids"],
        json!(["m1", "m2", "m3", "m4"])
    );
    let param_names: Vec<&str> = proposal["definition"]["params"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(param_names, ["prompt", "prompt_2"]);

    // Selected messages+parts: only the read_file part of m2.
    let (s, proposal) = call(
        &app,
        "POST",
        "/api/v1/workflow-proposals",
        &token,
        Some(json!({
            "conversation_id": conv,
            "scope": {"kind": "selected", "message_ids": ["m1", "m2"],
                      "parts": [{"message_id": "m2", "part_index": 1}]},
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{proposal}");
    assert_eq!(proposal["status"], json!("validated"), "{proposal}");
    let keys: Vec<&str> = proposal["definition"]["transitions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys, ["tool_1"]);
    assert_eq!(
        proposal["source_scope"]["part_refs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // Unknown message / part indexes are errors, never dropped.
    for scope in [
        json!({"kind": "selected", "message_ids": ["nope"]}),
        json!({"kind": "selected", "message_ids": ["m2"],
               "parts": [{"message_id": "m2", "part_index": 99}]}),
        json!({"kind": "prompt_unit", "message_id": "m2"}),
        json!({"kind": "everything"}),
    ] {
        let (s, body) = call(
            &app,
            "POST",
            "/api/v1/workflow-proposals",
            &token,
            Some(json!({"conversation_id": conv, "scope": scope})),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
    }
    let (s, _) = call(
        &app,
        "POST",
        "/api/v1/workflow-proposals",
        &token,
        Some(json!({
            "conversation_id": "missing",
            "scope": {"kind": "branch", "branch_id": "main"},
        })),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn llm_draft_untrusted_rejected_then_revised_and_run() {
    let (app, token, _state) = setup(true).await;
    let conv = seeded(&app, &token).await;
    let scope = json!({"kind": "prompt_unit", "message_id": "m1"});
    // Draft claiming pure for an agent task + out-of-scope provenance
    // + unknown field: recorded rejected with every error listed.
    let (s, proposal) = call(
        &app,
        "POST",
        "/api/v1/workflow-proposals",
        &token,
        Some(json!({
            "conversation_id": conv, "scope": scope,
            "llm_draft": {
                "definition": {
                    "schema_version": "raxor.workflow-template.v1",
                    "params": [{"name": "prompt", "type": "string", "required": true}],
                    "places": [{"key": "start", "is_start": true},
                               {"key": "done", "is_end": true}],
                    "transitions": [{"key": "agent",
                        "handler_key": "raxor.agent_task", "evil": "x",
                        "args": {"instruction": "do it"}}],
                    "arcs": [{"from": "start", "to": "agent"},
                             {"from": "agent", "to": "done"}],
                },
                "transition_provenance": [{
                    "transition_key": "agent", "effect_class": "pure",
                    "source_refs": [{"message_id": "m5", "part_index": 0}],
                }],
            },
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{proposal}");
    assert_eq!(proposal["status"], json!("rejected"));
    assert_eq!(proposal["source_kind"], json!("llm_draft"));
    assert!(proposal["definition"].is_null());
    let codes: Vec<&str> = proposal["validation_errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["code"].as_str().unwrap())
        .collect();
    assert!(codes.contains(&"unknown_field"), "{codes:?}");
    assert!(codes.contains(&"effect_class_downgrade"), "{codes:?}");
    assert!(codes.contains(&"provenance_outside_scope"), "{codes:?}");
    let proposal_id = proposal["id"].as_str().unwrap().to_string();
    // Rejected proposals cannot publish.
    let (s, _) = call(
        &app,
        "POST",
        &format!("/api/v1/workflow-proposals/{proposal_id}/publish"),
        &token,
        Some(json!({"acknowledge_review_flags": true})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);

    // Revise with a valid pure deterministic draft + provenance.
    let (s, revised) = call(
        &app,
        "POST",
        &format!("/api/v1/workflow-proposals/{proposal_id}/revise"),
        &token,
        Some(json!({
            "llm_draft": {
                "definition": {
                    "schema_version": "raxor.workflow-template.v1",
                    "params": [{"name": "prompt", "type": "string", "required": true}],
                    "places": [{"key": "start", "is_start": true},
                               {"key": "done", "is_end": true}],
                    "transitions": [{"key": "map", "handler_key": "builtin.map",
                        "output_mappings": [{"to": "/echo", "from": "/params/prompt"}]}],
                    "arcs": [{"from": "start", "to": "map"},
                             {"from": "map", "to": "done"}],
                },
                "transition_provenance": [{
                    "transition_key": "map",
                    "source_refs": [{"message_id": "m1"}],
                }],
            },
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{revised}");
    assert_eq!(revised["status"], json!("validated"));
    assert_eq!(revised["classifications"][0]["effect_class"], json!("pure"));
    let (s, fetched) = call(
        &app,
        "GET",
        &format!("/api/v1/workflow-proposals/{proposal_id}"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let kinds: Vec<&str> = fetched["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            "WorkflowDefinitionProposed",
            "WorkflowDefinitionRejected",
            "WorkflowDefinitionRevised",
            "WorkflowDefinitionValidated",
        ]
    );

    // Explicit publish -> immutable revision -> deterministic run.
    let (s, published) = call(
        &app,
        "POST",
        &format!("/api/v1/workflow-proposals/{proposal_id}/publish"),
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{published}");
    let template_id = published["workflow_template_id"]
        .as_str()
        .unwrap()
        .to_string();
    let (s, run) = call_headers(
        &app,
        "POST",
        "/api/v1/workflow-runs",
        &token,
        Some(json!({
            "conversation_id": conv, "template_id": template_id,
            "params": {"prompt": "hello"},
        })),
        &[("idempotency-key", "conv-run-1")],
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{run}");
    let run_id = run["workflow_run_id"].as_str().unwrap().to_string();
    for _ in 0..200 {
        let (s, snapshot) = call(
            &app,
            "GET",
            &format!("/api/v1/workflow-runs/{run_id}"),
            &token,
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{snapshot}");
        if snapshot["status"] == "completed" {
            assert_eq!(snapshot["template_hash"], published["definition_hash"]);
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("converted workflow run never completed");
}
