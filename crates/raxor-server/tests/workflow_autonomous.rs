//! Wave C autonomous conversion acceptance (fake provider):
//! exact deterministic pass publishes with evidence + chat steps,
//! mismatch -> LLM repair -> pass, bounded fail never publishes,
//! fuzzy judge pass/fail/inconclusive, mocked steps not proven,
//! deterministic param-default repair, script-handler draft
//! repair blocker (draft only, never referenced/committed), and
//! manual publish warning without an equivalence pass.
use axum::{
    body::Body,
    extract::State,
    http::{Request, StatusCode},
    response::Response,
    routing::post,
    Json, Router,
};
use raxor_server::{build_state, config::Config, router, AppState};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

async fn setup() -> (Router, String, AppState, PathBuf) {
    let dir = std::env::temp_dir().join(format!("raxor-auto-{}", raxor_core::new_id()));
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

// ---------- scripted fake LLM provider ----------

#[derive(Default, Clone)]
struct Recorded {
    bodies: Vec<Value>,
}

fn sse_text(model: &str, text: &str) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/event-stream")
        .body(Body::from(format!(
            "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
            json!({"model": model, "choices": [{"delta": {"content": text}}]}),
            json!({"model": model, "choices": [{"delta": {},
                   "finish_reason": "stop"}]}),
            json!({"model": model, "choices": [], "usage": {
                "prompt_tokens": 10, "completion_tokens": 5}}),
        )))
        .unwrap()
}

fn extract_between<'a>(text: &'a str, from: &str, to: &str) -> Option<&'a str> {
    let start = text.find(from)? + from.len();
    let end = text[start..].find(to)? + start;
    Some(text[start..end].trim())
}

async fn fake_chat(
    State(shared): State<Arc<Mutex<Recorded>>>,
    Json(body): Json<Value>,
) -> Response {
    shared.lock().unwrap().bodies.push(body.clone());
    let model = body["model"].as_str().unwrap_or("").to_string();
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let system = messages
        .iter()
        .filter(|m| m["role"] == "system")
        .filter_map(|m| m["content"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let user = messages
        .iter()
        .rev()
        .find(|m| m["role"] == "user")
        .and_then(|m| m["content"].as_str())
        .unwrap_or_default()
        .to_string();
    let text = if system.contains("equivalence judge") {
        match model.as_str() {
            "judge-pass" => json!({"score": 0.95, "equivalent": true,
                       "rationale": "same substantive answer"})
            .to_string(),
            "judge-fail" => json!({"score": 0.2, "equivalent": false,
                       "rationale": "different substance"})
            .to_string(),
            _ => "I cannot decide this one.".to_string(),
        }
    } else if system.contains("repair workflow template") {
        let definition: Value = extract_between(
            &user,
            "Current template definition JSON:\n",
            "\n\nExpected output",
        )
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_else(|| json!({}));
        match model.as_str() {
            "reviser-fix" => {
                let expected = extract_between(
                    &user,
                    "Expected output (source chat):\n",
                    "\n\nEquivalence report",
                )
                .unwrap_or_default()
                .to_string();
                let mut revised = definition.clone();
                for t in revised["transitions"].as_array_mut().unwrap() {
                    if t["handler_key"] == "builtin.map" {
                        t["args"] = json!({"set": {"text": expected}});
                    }
                }
                json!({
                    "definition": revised,
                    "transition_provenance": [{
                        "transition_key": "map", "source_refs": [],
                        // Downgrade attempt is impossible here (pure
                        // is correct); claim external to prove the
                        // server keeps classifications sane.
                        "effect_class": "pure",
                    }],
                    "rationale": "map output text was wrong; set it from the source answer shape",
                    "script_handler_draft": null,
                })
                .to_string()
            }
            "reviser-draft" => {
                let mut revised = definition.clone();
                revised["transitions"][0]["handler_key"] = json!("acme.repair.fixer");
                revised["transitions"][0]["args"] = json!({});
                json!({
                    "definition": revised,
                    "transition_provenance": [],
                    "rationale": "needs a script handler",
                    "script_handler_draft": {
                        "namespace": "acme.repair",
                        "name": "fixer",
                        "language": "python",
                        "source": "import json,sys\nprint(json.dumps({'text':'fixed'}))\n",
                        "description": "repair fixer",
                        "effect_class": "pure",
                        "mutating": false,
                    },
                })
                .to_string()
            }
            _ => json!({
                "definition": definition,
                "transition_provenance": [],
                "rationale": "no change (stuck reviser)",
                "script_handler_draft": null,
            })
            .to_string(),
        }
    } else {
        // agent_task execution under the readonly dry-run policy.
        "The answer is forty-two.".to_string()
    };
    sse_text(&model, &text)
}

async fn fake_provider() -> String {
    let shared = Arc::new(Mutex::new(Recorded::default()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let provider = Router::new()
        .route("/v1/chat/completions", post(fake_chat))
        .with_state(shared);
    tokio::spawn(async move {
        axum::serve(listener, provider).await.unwrap();
    });
    format!("http://{addr}/v1")
}

async fn llm_profile(app: &Router, token: &str, base_url: &str, id: &str, model: &str) {
    let (s, profile) = call(
        app,
        "POST",
        "/api/v1/profiles",
        token,
        Some(json!({
            "id": id, "name": id, "executor_kind": "llm",
            "llm_preset": "generic", "llm_base_url": base_url,
            "llm_model": model,
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{profile}");
}

// ---------- proposal fixtures ----------

async fn conversation_with_answer(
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
        Some(json!({"title": "auto"})),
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

fn map_definition(text: &str, required_prompt: bool) -> Value {
    json!({
        "schema_version": "raxor.workflow-template.v1",
        "params": [{"name": "prompt", "type": "string",
                    "required": required_prompt,
                    "default": if required_prompt { Value::Null }
                               else { json!("What is the answer?") }}],
        "places": [{"key": "start", "is_start": true},
                   {"key": "done", "is_end": true}],
        "transitions": [{"key": "map", "handler_key": "builtin.map",
                         "args": {"set": {"text": text}}}],
        "arcs": [{"from": "start", "to": "map"},
                 {"from": "map", "to": "done"}],
    })
}

async fn propose_draft(
    app: &Router,
    token: &str,
    conv: &str,
    definition: Value,
    provenance: Value,
) -> Value {
    let (s, proposal) = call(
        app,
        "POST",
        "/api/v1/workflow-proposals",
        token,
        Some(json!({
            "conversation_id": conv, "name": "Answer workflow",
            "scope": {"kind": "prompt_unit",
                      "message_id": format!("{conv}-m1")},
            "llm_draft": {"definition": definition,
                          "transition_provenance": provenance},
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{proposal}");
    assert_eq!(proposal["status"], "validated", "{proposal}");
    proposal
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

async fn proposal_status(app: &Router, token: &str, proposal_id: &str) -> Value {
    let (s, proposal) = call(
        app,
        "GET",
        &format!("/api/v1/workflow-proposals/{proposal_id}"),
        token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{proposal}");
    proposal
}

// ---------- tests ----------

#[tokio::test]
async fn exact_pass_publishes_with_evidence_and_chat_steps() {
    let (app, token, _state, _dir) = setup().await;
    let conv = conversation_with_answer(
        &app,
        &token,
        "What is the answer?",
        "Answer: 42",
        json!([{"type": "text", "text": "Answer: 42"}]),
    )
    .await;
    let proposal = propose_draft(
        &app,
        &token,
        &conv,
        map_definition("Answer: 42", false),
        json!([{"transition_key": "map",
                "source_refs": [{"message_id": format!("{conv}-m2")}]}]),
    )
    .await;
    let proposal_id = proposal["id"].as_str().unwrap().to_string();
    let record = autonomous(
        &app,
        &token,
        &proposal_id,
        json!({"acknowledge_review_flags": true}),
    )
    .await;
    assert_eq!(record["status"], "published", "{record}");
    assert_eq!(record["iterations"].as_array().unwrap().len(), 1);
    let compare = &record["iterations"][0]["compare"];
    assert_eq!(compare["verdict"], "pass", "{record}");
    assert_eq!(compare["final"]["kind"], "exact");
    assert_eq!(compare["not_proven"], json!([]));
    // Evidence: dry-run id, pinned hash, verdict, mocks caveat —
    // and the same evidence in the published revision provenance.
    let evidence = &record["evidence"];
    assert_eq!(evidence["verdict"], "pass");
    assert_eq!(evidence["dry_run_ids"].as_array().unwrap().len(), 1);
    assert!(evidence["pinned_input_hashes"][0].as_str().unwrap().len() >= 32);
    assert!(evidence["mocks_caveat"]
        .as_str()
        .unwrap()
        .contains("not proven"));
    let provenance =
        &record["result"]["proposal"]["revision"]["provenance_json"]["autonomous_conversion"];
    assert_eq!(provenance["verdict"], "pass", "{record}");
    assert_eq!(provenance["autonomous_id"], record["id"]);
    let after = proposal_status(&app, &token, &proposal_id).await;
    assert_eq!(after["status"], "published");
    assert!(after["workflow_template_revision_id"].is_string());
    // Chat-mapped steps: convert/dry_run/compare/publish tool parts.
    let (s, messages) = call(
        &app,
        "GET",
        &format!("/api/v1/messages?conversation_id={conv}"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{messages}");
    let auto_msg = messages["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["run_id"] == record["id"])
        .expect("autonomous chat message");
    let tools: Vec<&str> = auto_msg["parts_json"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["toolName"].as_str())
        .collect();
    assert_eq!(
        tools,
        [
            "autonomous_conversion.convert",
            "autonomous_conversion.dry_run",
            "autonomous_conversion.compare",
            "autonomous_conversion.publish",
        ],
        "{auto_msg}"
    );
    assert!(auto_msg["content_json"]["text"]
        .as_str()
        .unwrap()
        .contains("published"));

    // Manual publish of a fresh proposal warns: no equivalence pass.
    let conv2 =
        conversation_with_answer(&app, &token, "What is the answer?", "Answer: 42", json!([]))
            .await;
    let proposal2 = propose_draft(
        &app,
        &token,
        &conv2,
        map_definition("Answer: 42", false),
        json!([{"transition_key": "map", "source_refs": []}]),
    )
    .await;
    let (s, published) = call(
        &app,
        "POST",
        &format!(
            "/api/v1/workflow-proposals/{}/publish",
            proposal2["id"].as_str().unwrap()
        ),
        &token,
        Some(json!({"acknowledge_review_flags": true})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{published}");
    assert!(published["equivalence_warning"]
        .as_str()
        .unwrap()
        .contains("without an autonomous-conversion equivalence pass"));
}

#[tokio::test]
async fn mismatch_repair_then_pass() {
    let (app, token, _state, _dir) = setup().await;
    let base = fake_provider().await;
    llm_profile(&app, &token, &base, "reviser", "reviser-fix").await;
    let conv =
        conversation_with_answer(&app, &token, "What is the answer?", "Answer: 42", json!([]))
            .await;
    let proposal = propose_draft(
        &app,
        &token,
        &conv,
        map_definition("Answer: 41", false),
        json!([{"transition_key": "map",
                "source_refs": [{"message_id": format!("{conv}-m2")}]}]),
    )
    .await;
    let proposal_id = proposal["id"].as_str().unwrap().to_string();
    let record = autonomous(
        &app,
        &token,
        &proposal_id,
        json!({"profile_id": "reviser", "acknowledge_review_flags": true}),
    )
    .await;
    assert_eq!(record["status"], "published", "{record}");
    let iterations = record["iterations"].as_array().unwrap();
    assert_eq!(iterations.len(), 2, "{record}");
    assert_eq!(iterations[0]["compare"]["verdict"], "fail");
    assert_eq!(iterations[0]["repair"]["outcome"], "revised");
    assert_eq!(iterations[0]["repair"]["method"], "llm_reviser");
    assert!(iterations[0]["repair"]["diff"]["transitions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["transition_key"] == "map"));
    assert_eq!(iterations[1]["compare"]["verdict"], "pass");
    assert_eq!(record["evidence"]["attempts"], 2);
}

#[tokio::test]
async fn bounded_fail_never_publishes() {
    let (app, token, _state, _dir) = setup().await;
    let base = fake_provider().await;
    llm_profile(&app, &token, &base, "stuck", "reviser-stuck").await;
    let conv =
        conversation_with_answer(&app, &token, "What is the answer?", "Answer: 42", json!([]))
            .await;
    let proposal = propose_draft(
        &app,
        &token,
        &conv,
        map_definition("Answer: 41", false),
        json!([{"transition_key": "map", "source_refs": []}]),
    )
    .await;
    let proposal_id = proposal["id"].as_str().unwrap().to_string();
    let record = autonomous(
        &app,
        &token,
        &proposal_id,
        json!({"profile_id": "stuck", "max_iterations": 2,
               "acknowledge_review_flags": true}),
    )
    .await;
    assert_eq!(record["status"], "failed", "{record}");
    // 1 initial attempt + 2 bounded repairs, then stop.
    assert_eq!(record["iterations"].as_array().unwrap().len(), 3);
    assert!(record["failure"]["message"]
        .as_str()
        .unwrap()
        .contains("left unpublished"));
    assert!(!record["failure"]["next_actions"]
        .as_array()
        .unwrap()
        .is_empty());
    let after = proposal_status(&app, &token, &proposal_id).await;
    assert_eq!(after["status"], "validated", "{after}");
    assert_eq!(after["workflow_template_id"], Value::Null);
    // Cap is enforced at the API boundary.
    let (s, err) = call(
        &app,
        "POST",
        &format!("/api/v1/workflow-proposals/{proposal_id}/autonomous-convert"),
        &token,
        Some(json!({"max_iterations": 99})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{err}");
}

#[tokio::test]
async fn fuzzy_judge_pass_fail_inconclusive() {
    let (app, token, _state, _dir) = setup().await;
    let base = fake_provider().await;
    llm_profile(&app, &token, &base, "agent-llm", "agent-model").await;
    llm_profile(&app, &token, &base, "judge-ok", "judge-pass").await;
    llm_profile(&app, &token, &base, "judge-no", "judge-fail").await;
    llm_profile(&app, &token, &base, "judge-broken", "judge-broken").await;
    let agent_definition = json!({
        "schema_version": "raxor.workflow-template.v1",
        "params": [{"name": "prompt", "type": "string", "required": false,
                    "default": "What is the answer?"}],
        "places": [{"key": "start", "is_start": true},
                   {"key": "done", "is_end": true}],
        "transitions": [{"key": "agent", "handler_key": "raxor.agent_task",
                         "args": {"profile_id": "agent-llm",
                                  "instruction": "Answer the prompt"}}],
        "arcs": [{"from": "start", "to": "agent"},
                 {"from": "agent", "to": "done"}],
    });
    let provenance = json!([{
        "transition_key": "agent",
        "source_refs": [],
        "effect_class": "external_non_idempotent",
        "idempotency_policy": "reviewed: single attempt, no blind retry",
    }]);
    for (judge, want_status, want_verdict) in [
        ("judge-ok", "published", "pass"),
        ("judge-no", "failed", "fail"),
        ("judge-broken", "inconclusive", "inconclusive"),
    ] {
        let conv =
            conversation_with_answer(&app, &token, "What is the answer?", "Answer: 42", json!([]))
                .await;
        let proposal = propose_draft(
            &app,
            &token,
            &conv,
            agent_definition.clone(),
            provenance.clone(),
        )
        .await;
        let proposal_id = proposal["id"].as_str().unwrap().to_string();
        let record = autonomous(
            &app,
            &token,
            &proposal_id,
            json!({
                "judge_profile_id": judge,
                "judge_threshold": 0.8,
                "max_iterations": 0,
                "agent_task_policy": "readonly",
                "acknowledge_review_flags": true,
            }),
        )
        .await;
        assert_eq!(record["status"], want_status, "judge {judge}: {record}");
        let compare = &record["iterations"][0]["compare"];
        assert_eq!(compare["verdict"], want_verdict, "judge {judge}: {record}");
        assert_eq!(compare["final"]["kind"], "fuzzy_llm_judge");
        assert_eq!(compare["final"]["judge_profile_id"], judge);
        if want_verdict == "pass" {
            assert!(compare["final"]["score"].as_f64().unwrap() >= 0.8);
            assert_eq!(record["evidence"]["judge"]["profile_id"], judge);
        }
        if want_verdict != "pass" {
            let after = proposal_status(&app, &token, &proposal_id).await;
            assert_eq!(after["status"], "validated", "judge {judge}: {after}");
        }
    }
}

#[tokio::test]
async fn mocked_step_not_proven_no_publish() {
    let (app, token, _state, _dir) = setup().await;
    // Deterministic conversion of a tool-call chat: the tool
    // transition is an agent_task, mocked (recorded replay) under
    // the default policy — wiring shown, execution not proven.
    let conv = conversation_with_answer(
        &app,
        &token,
        "Check the file",
        "Done, hello",
        json!([
            {"type": "tool-call", "toolCallId": "tc1",
             "toolName": "read_file", "args": {"path": "notes.txt"},
             "result": "hello\n"},
            {"type": "text", "text": "Done, hello"},
        ]),
    )
    .await;
    let (s, proposal) = call(
        &app,
        "POST",
        "/api/v1/workflow-proposals",
        &token,
        Some(json!({
            "conversation_id": conv, "name": "Check file",
            "scope": {"kind": "prompt_unit",
                      "message_id": format!("{conv}-m1")},
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{proposal}");
    assert_eq!(proposal["status"], "validated", "{proposal}");
    let proposal_id = proposal["id"].as_str().unwrap().to_string();
    let record = autonomous(
        &app,
        &token,
        &proposal_id,
        json!({"max_iterations": 0, "acknowledge_review_flags": true}),
    )
    .await;
    assert_eq!(record["status"], "inconclusive", "{record}");
    let compare = &record["iterations"][0]["compare"];
    assert_eq!(compare["verdict"], "inconclusive");
    assert!(
        compare["not_proven"]
            .as_array()
            .unwrap()
            .iter()
            .any(|k| k == "tool_1"),
        "{record}"
    );
    let tool = compare["transitions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["transition_key"] == "tool_1")
        .unwrap()
        .clone();
    assert_eq!(tool["status"], "mocked_not_proven");
    assert!(tool["detail"].as_str().unwrap().contains("NOT proven"));
    let after = proposal_status(&app, &token, &proposal_id).await;
    assert_eq!(after["status"], "validated");
    assert_eq!(after["workflow_template_id"], Value::Null);
}

#[tokio::test]
async fn deterministic_param_default_repair() {
    let (app, token, _state, _dir) = setup().await;
    let conv =
        conversation_with_answer(&app, &token, "What is the answer?", "Answer: 42", json!([]))
            .await;
    // Required prompt param, no default, no supplied params: the
    // dry run cannot start; deterministic repair sets the default
    // from the source prompt before any LLM is consulted.
    let proposal = propose_draft(
        &app,
        &token,
        &conv,
        map_definition("Answer: 42", true),
        json!([{"transition_key": "map", "source_refs": []}]),
    )
    .await;
    let proposal_id = proposal["id"].as_str().unwrap().to_string();
    let record = autonomous(
        &app,
        &token,
        &proposal_id,
        json!({"params": {}, "acknowledge_review_flags": true}),
    )
    .await;
    assert_eq!(record["status"], "published", "{record}");
    let iterations = record["iterations"].as_array().unwrap();
    assert_eq!(iterations.len(), 2, "{record}");
    assert!(iterations[0]["dry_run_error"].is_string(), "{record}");
    assert_eq!(iterations[0]["repair"]["method"], "deterministic");
    assert_eq!(iterations[1]["compare"]["verdict"], "pass");
}

#[tokio::test]
async fn script_draft_repair_blocker() {
    let (app, token, _state, _dir) = setup().await;
    let base = fake_provider().await;
    llm_profile(&app, &token, &base, "drafter", "reviser-draft").await;
    let conv =
        conversation_with_answer(&app, &token, "What is the answer?", "Answer: 42", json!([]))
            .await;
    let proposal = propose_draft(
        &app,
        &token,
        &conv,
        map_definition("Answer: 41", false),
        json!([{"transition_key": "map", "source_refs": []}]),
    )
    .await;
    let proposal_id = proposal["id"].as_str().unwrap().to_string();
    let record = autonomous(
        &app,
        &token,
        &proposal_id,
        json!({"profile_id": "drafter", "acknowledge_review_flags": true}),
    )
    .await;
    assert_eq!(record["status"], "failed", "{record}");
    let repair = &record["iterations"][0]["repair"];
    assert_eq!(repair["outcome"], "blocked", "{record}");
    assert_eq!(
        repair["script_handler_draft"]["handler_key"],
        "acme.repair.fixer"
    );
    assert_eq!(repair["script_handler_draft"]["committed"], false);
    assert_eq!(repair["script_handler_draft"]["pushed"], false);
    assert!(repair["blocker"]
        .as_str()
        .unwrap()
        .contains("uncommitted/unpinned"));
    assert!(record["failure"]["next_actions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a.as_str().unwrap().contains("review/commit the draft")));
    // The definition referencing the draft was NOT applied and
    // nothing published.
    let after = proposal_status(&app, &token, &proposal_id).await;
    assert_eq!(after["status"], "validated");
    assert_eq!(
        after["definition"]["transitions"][0]["handler_key"],
        "builtin.map"
    );
    assert_eq!(after["workflow_template_id"], Value::Null);
}
