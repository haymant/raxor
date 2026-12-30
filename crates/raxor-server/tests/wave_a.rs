//! Wave A acceptance tests (docs/WAVES.md): A1 reattach, A3
//! user-title-wins, A4 CORS, A5 attachment ACP leg, A6/A7 approval
//! queue + nested subagent approval (server legs).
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

fn events(sse: &str) -> Vec<Value> {
    sse.lines()
        .filter_map(|l| l.strip_prefix("data:"))
        .filter_map(|d| serde_json::from_str(d.trim()).ok())
        .collect()
}

fn text_of(ev: &[Value]) -> String {
    ev.iter()
        .filter(|e| e["type"] == "TEXT_MESSAGE_CONTENT")
        .filter_map(|e| e["delta"].as_str())
        .collect()
}

// ---------- A4: CORS tightening ----------

#[tokio::test]
async fn cors_dev_default_loopback_only() {
    let (app, _token, dir) = setup().await;
    // Preflight from a loopback dev origin: allowed, echoed back.
    let (s, hdrs, _) = req(
        &app,
        "OPTIONS",
        "/api/v1/conversations",
        None,
        &[
            ("origin", "http://localhost:5173"),
            ("access-control-request-method", "POST"),
            (
                "access-control-request-headers",
                "authorization,content-type",
            ),
        ],
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        hdrs.get("access-control-allow-origin").unwrap(),
        "http://localhost:5173"
    );
    // 127.0.0.1 any port also allowed (Playwright/Vite dev).
    let (s, hdrs, _) = req(
        &app,
        "OPTIONS",
        "/ag-ui",
        None,
        &[
            ("origin", "http://127.0.0.1:5173"),
            ("access-control-request-method", "POST"),
        ],
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        hdrs.get("access-control-allow-origin").unwrap(),
        "http://127.0.0.1:5173"
    );
    // Foreign origin: no allow-origin header (browser blocks it).
    let (_s, hdrs, _) = req(
        &app,
        "OPTIONS",
        "/api/v1/conversations",
        None,
        &[
            ("origin", "https://evil.example.com"),
            ("access-control-request-method", "POST"),
        ],
        None,
    )
    .await;
    assert!(
        hdrs.get("access-control-allow-origin").is_none(),
        "foreign origin must not be allowed: {hdrs:?}"
    );
    // Lookalike hosts are not loopback.
    assert!(!raxor_server::origin_allowed(
        "http://localhost.evil.example.com",
        &[]
    ));
    assert!(!raxor_server::origin_allowed(
        "http://127.0.0.1.evil.com",
        &[]
    ));
    assert!(raxor_server::origin_allowed("http://[::1]:5173", &[]));
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn cors_public_origin_allowlist() {
    let (app, _token, dir) = setup_with_origin(Some(
        "https://chat.example.com, https://admin.example.com/".into(),
    ))
    .await;
    let (s, hdrs, _) = req(
        &app,
        "OPTIONS",
        "/api/v1/conversations",
        None,
        &[
            ("origin", "https://chat.example.com"),
            ("access-control-request-method", "GET"),
        ],
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        hdrs.get("access-control-allow-origin").unwrap(),
        "https://chat.example.com"
    );
    // With an explicit allowlist, loopback is no longer implicitly allowed.
    let (_s, hdrs, _) = req(
        &app,
        "OPTIONS",
        "/api/v1/conversations",
        None,
        &[
            ("origin", "http://localhost:5173"),
            ("access-control-request-method", "GET"),
        ],
        None,
    )
    .await;
    assert!(hdrs.get("access-control-allow-origin").is_none());
    std::fs::remove_dir_all(&dir).ok();
}

// ---------- A3: user-title-wins ----------

#[tokio::test]
async fn user_title_wins_over_agent_session_info() {
    let (app, token, dir) = setup().await;
    // Conversation created by a run adopts the agent title.
    let (s, _body) = post(
        &app,
        "/ag-ui",
        &token,
        json!({"threadId": "conv-title-1", "runId": "run-title-1",
               "messages": [{"id": "m1", "role": "user", "content": "hello title"}],
               "forwardedProps": {}}),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let conv = get_json(&app, "/api/v1/conversations/conv-title-1", &token).await;
    assert_eq!(conv["title"], "Fake: hello title", "{conv}");
    assert_eq!(conv["title_source"], "agent", "{conv}");

    // User rename via PATCH, then another run: agent title must not clobber.
    let (s, _, body) = req(
        &app,
        "PATCH",
        "/api/v1/conversations/conv-title-1",
        Some(&token),
        &[],
        Some(json!({"title": "My renamed thread"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let (s, _body) = post(
        &app,
        "/ag-ui",
        &token,
        json!({"threadId": "conv-title-1", "runId": "run-title-2",
               "messages": [{"id": "m2", "role": "user", "content": "another prompt"}],
               "forwardedProps": {}}),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let conv = get_json(&app, "/api/v1/conversations/conv-title-1", &token).await;
    assert_eq!(conv["title"], "My renamed thread", "{conv}");
    assert_eq!(conv["title_source"], "user", "{conv}");
    std::fs::remove_dir_all(&dir).ok();
}

// ---------- A5: attachment ACP leg ----------

#[tokio::test]
async fn attachments_reach_agent_as_acp_blocks() {
    let (app, token, dir) = setup().await;
    let (s, body) = post(
        &app,
        "/ag-ui",
        &token,
        json!({"threadId": "conv-att-1", "runId": "run-att-1",
               "messages": [{"id": "m1", "role": "user", "content": [
                   {"type": "text", "text": "look at these"},
                   {"type": "image",
                    "source": {"type": "data", "value": "iVBORw0KGgo=", "mimeType": "image/png"},
                    "metadata": {"filename": "pic.png"}},
                   {"type": "document",
                    "source": {"type": "data", "value": "aGVsbG8=", "mimeType": "text/plain"},
                    "metadata": {"filename": "notes.txt"}}
               ]}],
               "forwardedProps": {}}),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let text = text_of(&events(&body));
    assert!(
        text.contains("Received content blocks: image,resource"),
        "{text}"
    );
    // User message parts persist image/file for render-back on reload.
    let msgs = get_json(&app, "/api/v1/messages?conversation_id=conv-att-1", &token).await;
    let user = msgs["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "user")
        .unwrap()
        .clone();
    let parts = user["parts_json"].as_array().unwrap().clone();
    let kinds: Vec<&str> = parts.iter().filter_map(|p| p["type"].as_str()).collect();
    assert_eq!(kinds, ["text", "image", "file"], "{parts:?}");
    assert_eq!(parts[1]["filename"], "pic.png");
    assert_eq!(parts[2]["filename"], "notes.txt");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn attachment_blocks_capability_gated() {
    // Agent without image/embeddedContext caps: media degrades to a
    // text reference, never an unsupported ACP block.
    let input = json!({"messages": [{"id": "m1", "role": "user", "content": [
        {"type": "image",
         "source": {"type": "data", "value": "AAAA", "mimeType": "image/png"},
         "metadata": {"filename": "pic.png"}}
    ]}]});
    let p = raxor_server::bridge::extract_prompt(
        &input,
        &json!({"promptCapabilities": {"image": false, "embeddedContext": false}}),
    )
    .unwrap();
    assert_eq!(p.blocks.len(), 1);
    assert_eq!(p.blocks[0]["type"], "text");
    assert!(p.blocks[0]["text"]
        .as_str()
        .unwrap()
        .contains("does not declare image"));
    // With embeddedContext only, image rides as a resource blob.
    let p = raxor_server::bridge::extract_prompt(
        &input,
        &json!({"promptCapabilities": {"image": false, "embeddedContext": true}}),
    )
    .unwrap();
    assert_eq!(p.blocks[0]["type"], "resource");
    assert_eq!(p.blocks[0]["resource"]["mimeType"], "image/png");
}

// ---------- A7: nested subagent approval ----------

#[tokio::test]
async fn subagent_permission_tagged_and_resumes() {
    let (app, token, dir) = setup().await;
    let (s, body) = post(
        &app,
        "/ag-ui",
        &token,
        json!({"threadId": "conv-sub-1", "runId": "run-sub-1",
               "messages": [{"id": "m1", "role": "user",
                             "content": "subagent permission please"}],
               "forwardedProps": {}}),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let ev = events(&body);
    let interrupt = ev.iter().find(|e| e["type"] == "RUN_FINISHED").unwrap();
    assert_eq!(interrupt["outcome"]["type"], "interrupt", "{ev:?}");
    let intr = &interrupt["outcome"]["interrupts"][0];
    assert_eq!(
        intr["metadata"]["subagentSessionId"], "fake-child-1",
        "{intr}"
    );
    let approval_id = intr["id"].as_str().unwrap().to_string();
    // Durable row carries the tag too (queue badge / reload).
    let pending = get_json(&app, "/api/v1/approvals?status=pending", &token).await;
    let row = pending["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == approval_id)
        .unwrap()
        .clone();
    assert_eq!(row["target_json"]["subagentSessionId"], "fake-child-1");
    // Decide + resume: prompt continues to completion.
    let (s, _) = post(
        &app,
        &format!("/api/v1/approvals/{approval_id}/decision"),
        &token,
        json!({"decision": "allow_once"}),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (s, body) = post(
        &app,
        "/ag-ui",
        &token,
        json!({"threadId": "conv-sub-1", "runId": "run-sub-2", "messages": [],
               "forwardedProps": {"conversationId": "conv-sub-1"},
               "resume": [{"interruptId": approval_id, "status": "resolved",
                           "payload": {"approvalId": approval_id,
                                       "decision": "allow_once"}}]}),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(text_of(&events(&body)).contains("Permission granted"));
    std::fs::remove_dir_all(&dir).ok();
}

// ---------- A6: cross-conversation approvals queue (server leg) ----------

#[tokio::test]
async fn queue_lists_all_conversations_and_resumes_only_decided() {
    let (app, token, dir) = setup().await;
    let mut approval_ids = Vec::new();
    for conv in ["conv-q-1", "conv-q-2"] {
        let (s, body) = post(
            &app,
            "/ag-ui",
            &token,
            json!({"threadId": conv, "runId": format!("run-{conv}"),
                   "messages": [{"id": "m1", "role": "user",
                                 "content": "permission please"}],
                   "forwardedProps": {}}),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let ev = events(&body);
        let intr = ev.iter().find(|e| e["type"] == "RUN_FINISHED").unwrap()["outcome"]
            ["interrupts"][0]
            .clone();
        approval_ids.push(intr["id"].as_str().unwrap().to_string());
    }
    // Queue source: both pending, across conversations.
    let pending = get_json(&app, "/api/v1/approvals?status=pending", &token).await;
    let convs: Vec<&str> = pending["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["conversation_id"].as_str())
        .collect();
    assert!(
        convs.contains(&"conv-q-1") && convs.contains(&"conv-q-2"),
        "{convs:?}"
    );

    // Decide conv-q-1 from the queue (resumeGate shape: fresh runId,
    // forwarded conversationId of the *other* conversation).
    let (s, _) = post(
        &app,
        &format!("/api/v1/approvals/{}/decision", approval_ids[0]),
        &token,
        json!({"decision": "allow_once"}),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (s, body) = post(
        &app,
        "/ag-ui",
        &token,
        json!({"threadId": "conv-q-1", "runId": "run-q-resume", "messages": [],
               "forwardedProps": {"conversationId": "conv-q-1"},
               "resume": [{"interruptId": approval_ids[0], "status": "resolved",
                           "payload": {"approvalId": approval_ids[0],
                                       "decision": "allow_once"}}]}),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(text_of(&events(&body)).contains("Permission granted"));
    // The other conversation is untouched: still pending.
    let pending = get_json(&app, "/api/v1/approvals?status=pending", &token).await;
    let ids: Vec<&str> = pending["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["id"].as_str())
        .collect();
    assert_eq!(ids, [approval_ids[1].as_str()], "{ids:?}");

    // Elicitations are queue-listable too.
    let (s, body) = post(
        &app,
        "/ag-ui",
        &token,
        json!({"threadId": "conv-q-3", "runId": "run-q-3",
               "messages": [{"id": "m1", "role": "user", "content": "question please"}],
               "forwardedProps": {}}),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let pending = get_json(&app, "/api/v1/elicitations?status=pending", &token).await;
    assert_eq!(pending["items"].as_array().unwrap().len(), 1, "{pending}");
    assert_eq!(pending["items"][0]["conversation_id"], "conv-q-3");
    std::fs::remove_dir_all(&dir).ok();
}

// ---------- A1: resumable-stream reattach (server leg) ----------

#[tokio::test]
async fn reattach_replays_then_live_tails() {
    let (app, token, dir) = setup().await;
    // Start a slow-streaming run; do not await it (simulates the
    // original client still attached / disconnecting mid-run).
    let app2 = app.clone();
    let token2 = token.clone();
    let original = tokio::spawn(async move {
        post(
            &app2,
            "/ag-ui",
            &token2,
            json!({"threadId": "conv-stream-1", "runId": "run-stream-1",
                   "messages": [{"id": "m1", "role": "user",
                                 "content": "stream please"}],
                   "forwardedProps": {}}),
        )
        .await
    });
    // Let part one land, then reattach with a cursor.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let (s, body) = post(
        &app,
        "/ag-ui",
        &token,
        json!({"threadId": "conv-stream-1", "runId": "run-stream-1",
               "messages": [],
               "forwardedProps": {"conversationId": "conv-stream-1",
                                  "eventCursor": "seq:2"}}),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let ev = events(&body);
    let text = text_of(&ev);
    // Live tail: events emitted after the reattach still arrive, and
    // the stream ends with the run's RUN_FINISHED, not a truncation.
    assert!(text.contains("Stream part two."), "{text}");
    assert_eq!(ev.last().unwrap()["type"], "RUN_FINISHED", "{ev:?}");
    assert!(ev.iter().any(|e| e["type"] == "TOOL_CALL_START"), "{ev:?}");
    let (s, _orig) = original.await.unwrap();
    assert_eq!(s, StatusCode::OK);

    // Full replay from seq:0 after completion: exactly one RUN_STARTED.
    let (s, body) = post(
        &app,
        "/ag-ui",
        &token,
        json!({"threadId": "conv-stream-1", "runId": "run-stream-1",
               "messages": [],
               "forwardedProps": {"conversationId": "conv-stream-1",
                                  "eventCursor": "seq:0"}}),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let ev = events(&body);
    assert_eq!(
        ev.iter().filter(|e| e["type"] == "RUN_STARTED").count(),
        1,
        "{ev:?}"
    );
    assert_eq!(text_of(&ev).matches("Stream part one.").count(), 1);
    assert_eq!(text_of(&ev).matches("Stream part two.").count(), 1);
    std::fs::remove_dir_all(&dir).ok();
}
