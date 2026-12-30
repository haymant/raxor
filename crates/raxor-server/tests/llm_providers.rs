//! Direct LLM executor (docs/LLM-PROVIDERS.md): `executor_kind=
//! 'llm'` profiles against a fake standalone OpenAI-compatible
//! provider (in-process axum listener). Covers presets/health,
//! profile validation, secret-ref env resolution without key
//! leakage, chat AG-UI streaming + persistence + usage, workflow
//! `agent_task` + subagent children on LLM profiles, and provider
//! error / tool_calls surfacing. No embedded GGUF anywhere.
use axum::{
    body::Body,
    extract::State,
    http::{HeaderMap, Request, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use raxor_server::{build_state, config::Config, router, AppState};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

// ---------- fake OpenAI-compatible provider ----------

#[derive(Default, Clone)]
struct Recorded {
    chat_auth: Vec<Option<String>>,
    chat_bodies: Vec<Value>,
    models_auth: Vec<Option<String>>,
}

type Shared = Arc<Mutex<Recorded>>;

fn auth(headers: &HeaderMap) -> Option<String> {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
}

async fn fake_models(State(shared): State<Shared>, headers: HeaderMap) -> Response {
    shared.lock().unwrap().models_auth.push(auth(&headers));
    Json(json!({"object": "list", "data": [
        {"id": "fake-model", "object": "model"},
        {"id": "other-model", "object": "model"},
    ]}))
    .into_response()
}

async fn fake_chat(
    State(shared): State<Shared>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    {
        let mut rec = shared.lock().unwrap();
        rec.chat_auth.push(auth(&headers));
        rec.chat_bodies.push(body.clone());
    }
    let model = body["model"].as_str().unwrap_or("");
    let sse = |payload: String| {
        Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "text/event-stream")
            .body(Body::from(payload))
            .unwrap()
    };
    match model {
        "error-model" => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": {"message": "model exploded", "type": "server_error"}})),
        )
            .into_response(),
        "tool-model" => sse(format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({"model": model, "choices": [{"delta": {
                "tool_calls": [{"id": "call-1", "type": "function",
                                "function": {"name": "shell", "arguments": "{}"}}]
            }, "finish_reason": "tool_calls"}]})
        )),
        "slow-model" => {
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            sse("data: [DONE]\n\n".into())
        }
        "no-usage-model" => sse(format!(
            "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
            json!({"model": model, "choices": [{"delta": {"content": "quiet reply"}}]}),
            json!({"model": model, "choices": [{"delta": {}, "finish_reason": "stop"}]}),
        )),
        _ => sse(format!(
            "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
            json!({"model": model, "choices": [{"delta": {"role": "assistant", "content": "Hello "}}]}),
            json!({"model": model, "choices": [{"delta": {"content": "world"}}]}),
            json!({"model": model, "choices": [{"delta": {}, "finish_reason": "stop"}]}),
            json!({"model": model, "choices": [], "usage": {
                "prompt_tokens": 11, "completion_tokens": 7,
                "prompt_tokens_details": {"cached_tokens": 3}}}),
        )),
    }
}

async fn spawn_fake_provider() -> (String, Shared) {
    let shared: Shared = Arc::new(Mutex::new(Recorded::default()));
    let app = Router::new()
        .route("/v1/models", get(fake_models))
        .route("/v1/chat/completions", post(fake_chat))
        .with_state(shared.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}/v1"), shared)
}

// ---------- raxor app harness (mirrors workflow_latest_file) ----------

async fn setup() -> (Router, String, AppState) {
    let dir = std::env::temp_dir().join(format!("raxor-llm-{}", raxor_core::new_id()));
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
    (router(state.clone()), token, state)
}

async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    call_headers(app, method, uri, token, body, &[]).await
}

async fn call_headers(
    app: &Router,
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

async fn create_llm_profile(
    app: &Router,
    token: &str,
    id: &str,
    base_url: &str,
    model: &str,
    extra: Value,
) -> Value {
    let mut body = json!({
        "id": id, "name": format!("LLM {id}"),
        "executor_kind": "llm", "llm_preset": "generic",
        "llm_base_url": base_url, "llm_model": model,
    });
    if let (Some(obj), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
        for (k, v) in extra {
            obj.insert(k.clone(), v.clone());
        }
    }
    let (s, profile) = call(app, "POST", "/api/v1/profiles", token, Some(body)).await;
    assert_eq!(s, StatusCode::CREATED, "{profile}");
    profile
}

async fn conversation(app: &Router, token: &str) -> String {
    let (s, conv) = call(
        app,
        "POST",
        "/api/v1/conversations",
        token,
        Some(json!({"title": "llm"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{conv}");
    conv["id"].as_str().unwrap().to_string()
}

async fn publish(app: &Router, token: &str, def: Value) -> Value {
    let (s, tpl) = call(
        app,
        "POST",
        "/api/v1/workflow-templates",
        token,
        Some(json!({"name": "llm-wf", "definition": def, "publish": true})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{tpl}");
    tpl
}

async fn wait_run(app: &Router, token: &str, run_id: &str, want: &[&str]) -> Value {
    for _ in 0..600 {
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

fn agent_def(args: Value) -> Value {
    json!({
        "schema_version": "raxor.workflow-template.v1",
        "places": [{"key": "start", "is_start": true},
                   {"key": "done", "is_end": true}],
        "transitions": [{"key": "agent", "handler_key": "raxor.agent_task",
                         "args": args}],
        "arcs": [{"from": "start", "to": "agent"},
                 {"from": "agent", "to": "done"}]
    })
}

async fn launch(app: &Router, token: &str, conv: &str, tpl: &Value, key: &str) -> String {
    let (s, run) = call_headers(
        app,
        "POST",
        "/api/v1/workflow-runs",
        token,
        Some(json!({
            "conversation_id": conv, "template_id": tpl["id"], "params": {}
        })),
        &[("idempotency-key", key)],
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{run}");
    run["workflow_run_id"].as_str().unwrap().to_string()
}

// ---------- tests ----------

#[tokio::test(flavor = "multi_thread")]
async fn presets_health_and_profile_validation() {
    let (app, token, _state) = setup().await;
    let (base_url, shared) = spawn_fake_provider().await;
    std::env::set_var("RAXOR_TEST_LLM_HEALTH_KEY", "health-key-456");
    std::env::remove_var("RAXOR_TEST_LLM_MISSING_KEY");

    // Presets: bare array, standalone servers, editable defaults.
    let (s, presets) = call(&app, "GET", "/api/v1/llm-providers/presets", &token, None).await;
    assert_eq!(s, StatusCode::OK, "{presets}");
    let ids: Vec<&str> = presets
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["id"].as_str())
        .collect();
    assert_eq!(
        ids,
        ["omlx", "mlx-lm", "ollama", "lm-studio", "openai", "generic"]
    );
    let omlx = &presets[0];
    assert_eq!(omlx["base_url"], json!("http://127.0.0.1:8000/v1"));
    assert_eq!(omlx["api_key_required"], json!(false));
    assert_eq!(presets[4]["api_key_required"], json!(true)); // openai

    // Health: models listed; trailing /chat/completions normalized;
    // no auth header without a secret ref.
    let (s, health) = call(
        &app,
        "POST",
        "/api/v1/llm-providers/health",
        &token,
        Some(json!({"base_url": format!("{base_url}/chat/completions")})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{health}");
    assert_eq!(health["ok"], json!(true));
    assert_eq!(health["status"], json!(200));
    assert_eq!(health["models"], json!(["fake-model", "other-model"]));
    assert_eq!(health["error"], Value::Null);
    assert_eq!(shared.lock().unwrap().models_auth, vec![None]);

    // Health with secret ref: bearer sent, key never echoed back.
    let (s, health) = call(
        &app,
        "POST",
        "/api/v1/llm-providers/health",
        &token,
        Some(json!({"base_url": base_url,
                    "api_key_secret_ref": "env:RAXOR_TEST_LLM_HEALTH_KEY"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{health}");
    assert_eq!(health["ok"], json!(true));
    assert!(!health.to_string().contains("health-key-456"), "{health}");
    assert_eq!(
        shared.lock().unwrap().models_auth.last().cloned().flatten(),
        Some("Bearer health-key-456".to_string())
    );

    // Missing env var: clear health error naming the variable.
    let (s, health) = call(
        &app,
        "POST",
        "/api/v1/llm-providers/health",
        &token,
        Some(json!({"base_url": base_url,
                    "api_key_secret_ref": "RAXOR_TEST_LLM_MISSING_KEY"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{health}");
    assert_eq!(health["ok"], json!(false));
    assert_eq!(health["status"], Value::Null);
    assert!(
        health["error"]
            .as_str()
            .unwrap()
            .contains("RAXOR_TEST_LLM_MISSING_KEY"),
        "{health}"
    );

    // Unreachable provider: ok=false, no status, humanized error.
    let (s, health) = call(
        &app,
        "POST",
        "/api/v1/llm-providers/health",
        &token,
        Some(json!({"base_url": "http://127.0.0.1:9/v1"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{health}");
    assert_eq!(health["ok"], json!(false));
    assert_eq!(health["status"], Value::Null);
    assert!(
        health["error"]
            .as_str()
            .unwrap()
            .contains("could not connect"),
        "{health}"
    );

    // Profile validation.
    for (body, needle) in [
        (
            json!({"name": "x", "executor_kind": "llm", "llm_model": "m"}),
            "llm_base_url is required",
        ),
        (
            json!({"name": "x", "executor_kind": "llm",
                   "llm_base_url": "http://127.0.0.1:8000/v1"}),
            "llm_model is required",
        ),
        (
            json!({"name": "x", "executor_kind": "llm", "llm_preset": "bogus",
                   "llm_base_url": "http://127.0.0.1:8000/v1", "llm_model": "m"}),
            "llm_preset must be one of",
        ),
        (
            json!({"name": "x", "executor_kind": "llm",
                   "llm_base_url": "ftp://example.com", "llm_model": "m"}),
            "must start with http",
        ),
        (
            json!({"name": "x", "executor_kind": "llm",
                   "llm_base_url": "http://127.0.0.1:8000/v1", "llm_model": "m",
                   "llm_temperature": 3.5}),
            "llm_temperature must be between 0 and 2",
        ),
        (
            json!({"name": "x", "executor_kind": "llm",
                   "llm_base_url": "http://127.0.0.1:8000/v1", "llm_model": "m",
                   "llm_max_tokens": 0}),
            "llm_max_tokens must be a positive integer",
        ),
        (
            json!({"name": "x", "executor_kind": "llm",
                   "llm_base_url": "http://127.0.0.1:8000/v1", "llm_model": "m",
                   "llm_api_key_secret_ref": "vault://nope"}),
            "invalid llm_api_key_secret_ref",
        ),
    ] {
        let (s, v) = call(&app, "POST", "/api/v1/profiles", &token, Some(body)).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
        assert!(v["error"].as_str().unwrap().contains(needle), "{v}");
    }

    // Valid LLM profile: agent_id stored '', model_id mirrors
    // llm_model, fields round-trip through patch revisions.
    let profile = create_llm_profile(
        &app,
        &token,
        "local-llm",
        &format!("{base_url}/"),
        "fake-model",
        json!({"llm_temperature": 0.7, "llm_max_tokens": 512,
               "llm_api_key_secret_ref": "env:RAXOR_TEST_LLM_HEALTH_KEY"}),
    )
    .await;
    assert_eq!(profile["executor_kind"], json!("llm"));
    assert_eq!(profile["agent_id"], json!(""));
    assert_eq!(profile["model_id"], json!("fake-model"));
    assert_eq!(profile["llm_base_url"], json!(base_url));
    assert_eq!(profile["llm_temperature"], json!(0.7));
    assert_eq!(profile["llm_max_tokens"], json!(512));
    assert!(!profile.to_string().contains("health-key-456"), "{profile}");

    let (s, patched) = call(
        &app,
        "PATCH",
        "/api/v1/profiles/local-llm",
        &token,
        Some(json!({"llm_model": "other-model"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{patched}");
    assert_eq!(patched["revision"], json!(2));
    assert_eq!(patched["llm_model"], json!("other-model"));
    assert_eq!(patched["model_id"], json!("other-model"));
    assert_eq!(patched["executor_kind"], json!("llm"));
}

#[tokio::test(flavor = "multi_thread")]
async fn chat_ag_ui_stream_persist_usage_and_no_acp_session() {
    let (app, token, state) = setup().await;
    let (base_url, shared) = spawn_fake_provider().await;
    std::env::set_var("RAXOR_TEST_LLM_CHAT_KEY", "chat-key-789");
    create_llm_profile(
        &app,
        &token,
        "chat-llm",
        &base_url,
        "fake-model",
        json!({"instructions": "Be terse.",
               "llm_api_key_secret_ref": "RAXOR_TEST_LLM_CHAT_KEY",
               "llm_temperature": 0.2}),
    )
    .await;
    let conv = conversation(&app, &token).await;

    // Session state comes from the profile; no ACP session seeded.
    let (s, v) = call(
        &app,
        "POST",
        &format!("/api/v1/conversations/{conv}/acp-session"),
        &token,
        Some(json!({"profileId": "chat-llm"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["state"]["executorKind"], json!("llm"));
    assert_eq!(v["state"]["model"], json!("fake-model"));
    assert_eq!(v["state"]["llm"]["baseUrl"], json!(base_url));
    let sessions = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT id FROM acp_sessions WHERE conversation_id = ?",
        &[json!(conv)],
    )
    .await
    .unwrap();
    assert!(sessions.is_empty(), "{sessions:?}");

    // ACP mode is rejected for LLM profiles.
    let (s, v) = call(
        &app,
        "POST",
        &format!("/api/v1/conversations/{conv}/acp-mode"),
        &token,
        Some(json!({"profileId": "chat-llm", "modeId": "x"})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    assert!(v["error"].as_str().unwrap().contains("no ACP mode"), "{v}");

    // Chat run streams AG-UI text events.
    let (s, v) = call(
        &app,
        "POST",
        "/ag-ui",
        &token,
        Some(json!({
            "threadId": conv, "runId": "llm-chat-run-1",
            "messages": [{"id": "u1", "role": "user", "content": "say hello"}],
            "forwardedProps": {"conversationId": conv, "profileId": "chat-llm"},
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let raw = v["raw"].as_str().unwrap_or("");
    for needle in [
        "RUN_STARTED",
        "STATE_SNAPSHOT",
        "\"executorKind\":\"llm\"",
        "TEXT_MESSAGE_START",
        "Hello ",
        "world",
        "TEXT_MESSAGE_END",
        "RUN_FINISHED",
    ] {
        assert!(raw.contains(needle), "missing {needle} in {raw}");
    }
    // RUN_FINISHED must carry threadId (AG-UI schema); without it
    // the client renders a validation error under the reply.
    assert!(
        raw.contains(&format!(
            "\"type\":\"RUN_FINISHED\",\"threadId\":\"{conv}\""
        )),
        "RUN_FINISHED missing threadId in {raw}"
    );
    assert!(!raw.contains("chat-key-789"), "key leaked into stream");

    // Provider saw system instructions + prompt, stream + usage
    // options, temperature, and the bearer key from the env ref.
    {
        let rec = shared.lock().unwrap();
        assert_eq!(rec.chat_auth, vec![Some("Bearer chat-key-789".to_string())]);
        let body = &rec.chat_bodies[0];
        assert_eq!(body["model"], json!("fake-model"));
        assert_eq!(body["stream"], json!(true));
        assert_eq!(body["stream_options"]["include_usage"], json!(true));
        assert_eq!(body["temperature"], json!(0.2));
        assert_eq!(body["messages"][0]["role"], json!("system"));
        assert_eq!(body["messages"][0]["content"], json!("Be terse."));
        assert_eq!(
            body["messages"].as_array().unwrap().last().unwrap()["content"],
            json!("say hello")
        );
    }

    // Persistence: run row (no ACP session), user+assistant
    // messages, provider-reported usage linked to run/conversation.
    let run = raxor_server::db::fetch_one(
        &state.pool,
        "SELECT * FROM runs WHERE id = ?",
        &[json!("llm-chat-run-1")],
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(run["status"], json!("completed"));
    assert_eq!(run["acp_session_id"], Value::Null);
    assert_eq!(run["profile_id"], json!("chat-llm"));
    // Petri projection stamped like an ACP run, so the Workflow
    // dialog populates for LLM conversations and the run's events
    // carry the workflow id; main token settled at done.
    let workflow_id = run["workflow_id"]
        .as_str()
        .unwrap_or_else(|| panic!("LLM run has no workflow_id: {run}"))
        .to_string();
    let projections = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT id FROM workflows WHERE id = ? AND run_id = ?",
        &[json!(workflow_id), json!("llm-chat-run-1")],
    )
    .await
    .unwrap();
    assert_eq!(projections.len(), 1, "projection row for LLM run");
    let tokens = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT p.place_key AS place_key FROM workflow_tokens t \
         JOIN workflow_places p ON p.id = t.place_id WHERE t.run_id = ?",
        &[json!("llm-chat-run-1")],
    )
    .await
    .unwrap();
    assert_eq!(tokens.len(), 1, "{tokens:?}");
    assert_eq!(tokens[0]["place_key"], json!("done"));
    let events = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT workflow_id FROM workflow_events WHERE run_id = ? ORDER BY sequence",
        &[json!("llm-chat-run-1")],
    )
    .await
    .unwrap();
    assert!(!events.is_empty(), "LLM run events recorded");
    assert!(
        events
            .iter()
            .all(|e| e["workflow_id"] == json!(workflow_id)),
        "all LLM events carry workflow_id: {events:?}"
    );
    let messages = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT role, content_json FROM messages WHERE conversation_id = ? ORDER BY sequence",
        &[json!(conv)],
    )
    .await
    .unwrap();
    assert_eq!(messages.len(), 2, "{messages:?}");
    assert_eq!(messages[0]["content_json"]["text"], json!("say hello"));
    assert_eq!(messages[1]["role"], json!("assistant"));
    assert_eq!(messages[1]["content_json"]["text"], json!("Hello world"));
    let usage = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT * FROM usage_records WHERE run_id = ?",
        &[json!("llm-chat-run-1")],
    )
    .await
    .unwrap();
    assert_eq!(usage.len(), 1, "{usage:?}");
    assert_eq!(usage[0]["input_tokens"], json!(11));
    assert_eq!(usage[0]["output_tokens"], json!(7));
    assert_eq!(usage[0]["cached_tokens"], json!(3));
    assert_eq!(usage[0]["model"], json!("fake-model"));
    assert_eq!(usage[0]["api"], json!("openai-compatible"));
    assert_eq!(usage[0]["conversation_id"], json!(conv));
    assert_eq!(usage[0]["completeness"], json!("complete"));

    // Second turn: bounded history includes the first exchange.
    let (s, v) = call(
        &app,
        "POST",
        "/ag-ui",
        &token,
        Some(json!({
            "threadId": conv, "runId": "llm-chat-run-2",
            "messages": [{"id": "u2", "role": "user", "content": "again"}],
            "forwardedProps": {"conversationId": conv, "profileId": "chat-llm"},
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let rec = shared.lock().unwrap();
    let contents: Vec<&str> = rec.chat_bodies[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["content"].as_str())
        .collect();
    assert_eq!(contents, ["Be terse.", "say hello", "Hello world", "again"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn chat_provider_error_tool_calls_and_unknown_usage() {
    let (app, token, state) = setup().await;
    let (base_url, _shared) = spawn_fake_provider().await;

    // Provider HTTP error -> RUN_ERROR with provider message, run
    // failed, no fabricated usage row counts.
    create_llm_profile(&app, &token, "err-llm", &base_url, "error-model", json!({})).await;
    let conv = conversation(&app, &token).await;
    let (s, v) = call(
        &app,
        "POST",
        "/ag-ui",
        &token,
        Some(json!({
            "threadId": conv, "runId": "llm-err-run",
            "messages": [{"id": "u1", "role": "user", "content": "boom"}],
            "forwardedProps": {"conversationId": conv, "profileId": "err-llm"},
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let raw = v["raw"].as_str().unwrap_or("");
    assert!(raw.contains("RUN_ERROR"), "{raw}");
    assert!(raw.contains("model exploded"), "{raw}");
    assert!(raw.contains("llm_provider_error"), "{raw}");
    let run = raxor_server::db::fetch_one(
        &state.pool,
        "SELECT status FROM runs WHERE id = ?",
        &[json!("llm-err-run")],
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(run["status"], json!("failed"));

    // tool_calls are surfaced as unsupported, never dropped.
    create_llm_profile(&app, &token, "tool-llm", &base_url, "tool-model", json!({})).await;
    let (s, v) = call(
        &app,
        "POST",
        "/ag-ui",
        &token,
        Some(json!({
            "threadId": conv, "runId": "llm-tool-run",
            "messages": [{"id": "u2", "role": "user", "content": "use a tool"}],
            "forwardedProps": {"conversationId": conv, "profileId": "tool-llm"},
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let raw = v["raw"].as_str().unwrap_or("");
    assert!(raw.contains("RUN_ERROR"), "{raw}");
    assert!(raw.contains("tool_calls"), "{raw}");
    assert!(raw.contains("no tools were offered"), "{raw}");

    // No usage from provider -> usage row with unknown (NULL)
    // counts, completeness unknown; text still delivered.
    create_llm_profile(
        &app,
        &token,
        "quiet-llm",
        &base_url,
        "no-usage-model",
        json!({}),
    )
    .await;
    let (s, v) = call(
        &app,
        "POST",
        "/ag-ui",
        &token,
        Some(json!({
            "threadId": conv, "runId": "llm-quiet-run",
            "messages": [{"id": "u3", "role": "user", "content": "hi"}],
            "forwardedProps": {"conversationId": conv, "profileId": "quiet-llm"},
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert!(v["raw"].as_str().unwrap_or("").contains("quiet reply"));
    let usage = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT * FROM usage_records WHERE run_id = ?",
        &[json!("llm-quiet-run")],
    )
    .await
    .unwrap();
    assert_eq!(usage.len(), 1, "{usage:?}");
    assert_eq!(usage[0]["input_tokens"], Value::Null);
    assert_eq!(usage[0]["output_tokens"], Value::Null);
    assert_eq!(usage[0]["completeness"], json!("unknown"));

    // Missing secret env var fails before a run row is created.
    std::env::remove_var("RAXOR_TEST_LLM_CHAT_MISSING");
    create_llm_profile(
        &app,
        &token,
        "secret-llm",
        &base_url,
        "fake-model",
        json!({"llm_api_key_secret_ref": "env:RAXOR_TEST_LLM_CHAT_MISSING"}),
    )
    .await;
    let (s, v) = call(
        &app,
        "POST",
        "/ag-ui",
        &token,
        Some(json!({
            "threadId": conv, "runId": "llm-secret-run",
            "messages": [{"id": "u4", "role": "user", "content": "hi"}],
            "forwardedProps": {"conversationId": conv, "profileId": "secret-llm"},
        })),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_GATEWAY, "{v}");
    assert!(
        v["error"]
            .as_str()
            .unwrap()
            .contains("RAXOR_TEST_LLM_CHAT_MISSING"),
        "{v}"
    );
    let run = raxor_server::db::fetch_one(
        &state.pool,
        "SELECT id FROM runs WHERE id = ?",
        &[json!("llm-secret-run")],
    )
    .await
    .unwrap();
    assert!(run.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn workflow_agent_task_and_subagent_children_on_llm_profile() {
    let (app, token, state) = setup().await;
    let (base_url, shared) = spawn_fake_provider().await;
    create_llm_profile(
        &app,
        &token,
        "wf-llm",
        &base_url,
        "fake-model",
        json!({"instructions": "Answer from the context package."}),
    )
    .await;
    let conv = conversation(&app, &token).await;

    // agent_task on the LLM profile completes with llm anchors.
    let tpl = publish(
        &app,
        &token,
        agent_def(json!({
            "profile_id": "wf-llm",
            "instruction": "summarize the package",
            "context_policy": {"include_params": [], "include_tokens": [],
                               "max_bytes": 8192, "history": {"mode": "none"}},
        })),
    )
    .await;
    let run_id = launch(&app, &token, &conv, &tpl, "llm-wf-1").await;
    let done = wait_run(&app, &token, &run_id, &["completed", "failed"]).await;
    assert_eq!(done["status"], json!("completed"), "{done}");
    let task = done["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["kind"] == "agent_task")
        .expect("agent task row")
        .clone();
    assert_eq!(task["status"], json!("completed"));
    assert_eq!(task["executor_key"], json!("llm"));
    assert_eq!(task["profile_id"], json!("wf-llm"));
    assert_eq!(task["agent_id"], json!(""));
    assert_eq!(task["session_record_id"], Value::Null);
    let output = &task["output_json"];
    assert_eq!(output["text"], json!("Hello world"), "{output}");
    assert_eq!(output["executor_key"], json!("llm"));
    assert_eq!(output["llm_model"], json!("fake-model"));
    assert_eq!(output["acp_session_id"], Value::Null);
    assert_eq!(output["usage"]["input_tokens"], json!(11));
    assert_eq!(output["usage"]["output_tokens"], json!(7));

    // No ACP session was created; provider run is cross-linked.
    let sessions = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT id FROM acp_sessions WHERE conversation_id = ?",
        &[json!(conv)],
    )
    .await
    .unwrap();
    assert!(sessions.is_empty(), "{sessions:?}");
    let provider_run = raxor_server::db::fetch_one(
        &state.pool,
        "SELECT * FROM runs WHERE task_id = ?",
        &[task["id"].clone()],
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(provider_run["acp_session_id"], Value::Null);
    assert_eq!(provider_run["workflow_run_id"], json!(run_id));
    assert_eq!(provider_run["status"], json!("completed"));

    // Usage linked to task + provider run + workflow run.
    let usage = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT * FROM usage_records WHERE task_id = ?",
        &[task["id"].clone()],
    )
    .await
    .unwrap();
    assert_eq!(usage.len(), 1, "{usage:?}");
    assert_eq!(usage[0]["run_id"], provider_run["id"]);
    assert_eq!(usage[0]["workflow_run_id"], json!(run_id));
    assert_eq!(usage[0]["input_tokens"], json!(11));

    // The provider received the bounded context package as a chat
    // message (instruction + package), system instructions first.
    {
        let rec = shared.lock().unwrap();
        let body = rec.chat_bodies.last().unwrap();
        assert_eq!(
            body["messages"][0]["content"],
            json!("Answer from the context package.")
        );
        let user = body["messages"][1]["content"].as_str().unwrap();
        assert!(user.contains("summarize the package"), "{user}");
        assert!(user.contains("Bounded context package"), "{user}");
        // No auth header: local profile without a secret ref.
        assert_eq!(rec.chat_auth.last().cloned().flatten(), None);
    }

    // Subagent dispatch children on the LLM profile complete via
    // the same path, with llm executor keys on child task rows.
    let tpl = publish(
        &app,
        &token,
        json!({
            "schema_version": "raxor.workflow-template.v1",
            "places": [{"key": "start", "is_start": true},
                       {"key": "done", "is_end": true}],
            "transitions": [{"key": "fanout",
                             "handler_key": "raxor.subagent_dispatch",
                             "args": {
                                 "join_policy": "collect_all",
                                 "max_concurrent": 2,
                                 "children": [
                                     {"key": "a", "profile_id": "wf-llm",
                                      "subagent_profile": "explore",
                                      "instruction": "child a"},
                                     {"key": "b", "profile_id": "wf-llm",
                                      "subagent_profile": "explore",
                                      "instruction": "child b"}
                                 ]}}],
            "arcs": [{"from": "start", "to": "fanout"},
                     {"from": "fanout", "to": "done"}]
        }),
    )
    .await;
    let run_id = launch(&app, &token, &conv, &tpl, "llm-wf-2").await;
    let done = wait_run(&app, &token, &run_id, &["completed", "failed"]).await;
    assert_eq!(done["status"], json!("completed"), "{done}");
    let children: Vec<&Value> = done["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["kind"] == "agent_task")
        .collect();
    assert_eq!(children.len(), 2, "{done}");
    assert!(children
        .iter()
        .all(|t| t["status"] == "completed" && t["executor_key"] == "llm"));
    assert!(children
        .iter()
        .all(|t| t["output_json"]["text"] == "Hello world"));

    // Provider error in a workflow task fails the run with the
    // provider message preserved.
    create_llm_profile(&app, &token, "wf-err", &base_url, "error-model", json!({})).await;
    let tpl = publish(
        &app,
        &token,
        agent_def(json!({"profile_id": "wf-err", "instruction": "boom"})),
    )
    .await;
    let run_id = launch(&app, &token, &conv, &tpl, "llm-wf-3").await;
    let done = wait_run(&app, &token, &run_id, &["completed", "failed"]).await;
    assert_eq!(done["status"], json!("failed"), "{done}");
    assert!(
        done.to_string().contains("model exploded"),
        "provider error preserved: {done}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn chat_cancel_and_workflow_timeout_abort_provider_request() {
    let (app, token, state) = setup().await;
    let (base_url, _shared) = spawn_fake_provider().await;
    create_llm_profile(&app, &token, "slow-llm", &base_url, "slow-model", json!({})).await;
    let conv = conversation(&app, &token).await;

    // Chat cancel: the run row flips to cancel_requested while the
    // provider is still thinking; the stream ends RUN_ERROR
    // cancelled instead of waiting out the provider.
    let chat_app = app.clone();
    let chat_token = token.clone();
    let chat_conv = conv.clone();
    let chat = tokio::spawn(async move {
        call(
            &chat_app,
            "POST",
            "/ag-ui",
            &chat_token,
            Some(json!({
                "threadId": chat_conv, "runId": "llm-slow-run",
                "messages": [{"id": "u1", "role": "user", "content": "slow"}],
                "forwardedProps": {"conversationId": chat_conv, "profileId": "slow-llm"},
            })),
        )
        .await
    });
    // Wait for the run row, then cancel it.
    for _ in 0..200 {
        let row = raxor_server::db::fetch_one(
            &state.pool,
            "SELECT status FROM runs WHERE id = ?",
            &[json!("llm-slow-run")],
        )
        .await
        .unwrap();
        if row.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let (s, v) = call(
        &app,
        "POST",
        "/api/v1/runs/llm-slow-run/cancel",
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (s, v) = tokio::time::timeout(std::time::Duration::from_secs(5), chat)
        .await
        .expect("cancelled chat stream ends promptly")
        .unwrap();
    assert_eq!(s, StatusCode::OK, "{v}");
    let raw = v["raw"].as_str().unwrap_or("");
    assert!(raw.contains("RUN_ERROR"), "{raw}");
    assert!(raw.contains("cancelled"), "{raw}");
    let run = raxor_server::db::fetch_one(
        &state.pool,
        "SELECT status FROM runs WHERE id = ?",
        &[json!("llm-slow-run")],
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(run["status"], json!("cancelled"));

    // Workflow timeout: transition timeout_ms aborts the request
    // and fails the run as timeout, well before the provider's
    // 10s sleep ends.
    let mut def = agent_def(json!({"profile_id": "slow-llm", "instruction": "slow"}));
    def["transitions"][0]["timeout_ms"] = json!(300);
    let tpl = publish(&app, &token, def).await;
    let run_id = launch(&app, &token, &conv, &tpl, "llm-wf-timeout").await;
    let done = wait_run(&app, &token, &run_id, &["completed", "failed"]).await;
    assert_eq!(done["status"], json!("failed"), "{done}");
    assert!(done.to_string().contains("timed out"), "{done}");
}
