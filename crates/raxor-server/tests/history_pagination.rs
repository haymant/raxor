//! Server-paginated chat history (LI 2026-12-28): latest page
//! first, cursor walk to older pages, no skip/repeat even with
//! duplicate sequences, limit clamping, unknown conversation 404.
use axum::{
    body::Body,
    http::{Request, StatusCode},
    Router,
};
use raxor_server::{build_state, config::Config, router, AppState};
use serde_json::{json, Value};
use tower::ServiceExt;

async fn setup() -> (Router, String, AppState) {
    let dir = std::env::temp_dir().join(format!("raxor-hist-{}", raxor_core::new_id()));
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
        fake_agent_bin: "raxor-fake-agent".into(),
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
    (router(state.clone()), token, state)
}

async fn call(
    app: &Router,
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
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 22)
        .await
        .unwrap();
    let v: Value =
        serde_json::from_slice(&bytes).unwrap_or(json!({"raw": String::from_utf8_lossy(&bytes)}));
    (status, v)
}

#[tokio::test]
async fn history_pages_latest_first_cursor_walk() {
    let (app, token, _state) = setup().await;
    let (s, conv) = call(
        &app,
        "POST",
        "/api/v1/conversations",
        &token,
        Some(json!({"title": "long chat"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{conv}");
    let cid = conv["id"].as_str().unwrap().to_string();
    // 75 messages; sequences deliberately duplicated in pairs
    // (import/seed shape) so the cursor must be a tuple, not
    // sequence alone.
    for i in 1..=75i64 {
        let (s, v) = call(
            &app,
            "POST",
            "/api/v1/messages",
            &token,
            Some(json!({
                "id": format!("m{i:03}"),
                "conversation_id": cid,
                "role": if i % 2 == 1 { "user" } else { "assistant" },
                "sequence": i / 2,
                "content_json": {"text": format!("message {i}")},
                "parts_json": [{"type": "text", "text": format!("message {i}")}],
                "branch_id": "main",
                "created_at": format!("2026-12-28T00:{:02}:{:02}Z", i / 60, i % 60),
            })),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
    }

    // Latest page: 30 newest, chronological within the page.
    let (s, page) = call(
        &app,
        "GET",
        &format!("/api/v1/conversations/{cid}/messages?limit=30"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{page}");
    assert_eq!(page["page"]["total"], 75);
    assert_eq!(page["page"]["has_more"], true);
    let ids: Vec<&str> = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), 30);
    assert_eq!(ids.first().copied(), Some("m046"));
    assert_eq!(ids.last().copied(), Some("m075"));

    // Cursor walk: older pages cover the rest exactly once.
    let mut seen: Vec<String> = ids.iter().map(|s| s.to_string()).collect();
    let mut cursor = page["page"]["next_before"].as_str().unwrap().to_string();
    for _ in 0..5 {
        let (s, page) = call(
            &app,
            "GET",
            &format!(
                "/api/v1/conversations/{cid}/messages?limit=30&before={}",
                urlencoding(&cursor)
            ),
            &token,
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{page}");
        for r in page["items"].as_array().unwrap() {
            seen.push(r["id"].as_str().unwrap().to_string());
        }
        if page["page"]["has_more"] == false {
            assert_eq!(page["page"]["next_before"], Value::Null);
            break;
        }
        cursor = page["page"]["next_before"].as_str().unwrap().to_string();
    }
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), 75, "every message exactly once: {seen:?}");
    assert_eq!(seen.first().map(|s| s.as_str()), Some("m001"));

    // Default limit is 30; oversized limit clamps to 200.
    let (_, page) = call(
        &app,
        "GET",
        &format!("/api/v1/conversations/{cid}/messages"),
        &token,
        None,
    )
    .await;
    assert_eq!(page["items"].as_array().unwrap().len(), 30);
    let (_, page) = call(
        &app,
        "GET",
        &format!("/api/v1/conversations/{cid}/messages?limit=9999"),
        &token,
        None,
    )
    .await;
    assert_eq!(page["page"]["limit"], 200);
    assert_eq!(page["items"].as_array().unwrap().len(), 75);
    assert_eq!(page["page"]["has_more"], false);

    // before_sequence simple cursor.
    let (_, page) = call(
        &app,
        "GET",
        &format!("/api/v1/conversations/{cid}/messages?limit=200&before_sequence=10"),
        &token,
        None,
    )
    .await;
    assert!(page["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["sequence"].as_i64().unwrap() < 10));

    // Unknown conversation + malformed params are errors, not
    // silent empty pages.
    let (s, _) = call(
        &app,
        "GET",
        "/api/v1/conversations/nope/messages",
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = call(
        &app,
        "GET",
        &format!("/api/v1/conversations/{cid}/messages?limit=abc"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = call(
        &app,
        "GET",
        &format!("/api/v1/conversations/{cid}/messages?before=garbage"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

fn urlencoding(s: &str) -> String {
    s.replace('|', "%7C").replace(':', "%3A")
}

#[tokio::test]
async fn steer_without_inbox_queues_instead_of_failing() {
    let (app, token, state) = setup().await;
    let (s, conv) = call(
        &app,
        "POST",
        "/api/v1/conversations",
        &token,
        Some(json!({"title": "steer fallback"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{conv}");
    let cid = conv["id"].as_str().unwrap().to_string();

    // No active run (just settled / stale UI): 202 queue, not 409.
    let (s, v) = call(
        &app,
        "POST",
        &format!("/api/v1/conversations/{cid}/steer"),
        &token,
        Some(json!({"text": "also check the tests"})),
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{v}");
    assert_eq!(v["mode"], "queue");
    assert_eq!(v["accepted"], false);

    // Active run row but no inbox (server restart replay / ACP /
    // autonomous loop): still queue with the reason labelled.
    // Seed the active run row directly (generic runs create is
    // not the surface under test).
    raxor_server::db::execute(
        &state.pool,
        "INSERT INTO runs (id, conversation_id, status, created_at) \
         VALUES ('run-active', ?, 'running', '2026-12-28T00:00:00Z')",
        &[json!(cid.clone())],
    )
    .await
    .unwrap();
    let (s, v) = call(
        &app,
        "POST",
        &format!("/api/v1/conversations/{cid}/steer"),
        &token,
        Some(json!({"text": "redirect please"})),
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{v}");
    assert_eq!(v["mode"], "queue");
    assert!(v["reason"].as_str().unwrap().contains("no steer channel"));

    // Registered inbox (live LLM loop, incl. continue/resume and
    // workflow agent_task): accepted as steer.
    let inbox = raxor_server::llm_tools::register_steer(&state, &cid, "run-live");
    let (s, v) = call(
        &app,
        "POST",
        &format!("/api/v1/conversations/{cid}/steer"),
        &token,
        Some(json!({"text": "focus on the parser"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["mode"], "steer");
    assert_eq!(v["accepted"], true);
    assert_eq!(raxor_server::llm_tools::steer_pending(&inbox), 1);
    raxor_server::llm_tools::unregister_steer(&state, &cid, "run-live");

    // Unknown conversation is still a real 404.
    let (s, _) = call(
        &app,
        "POST",
        "/api/v1/conversations/nope/steer",
        &token,
        Some(json!({"text": "hi"})),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn summary_parts_stub_heavy_bodies_full_parts_on_expand() {
    let (app, token, _state) = setup().await;
    let (s, conv) = call(
        &app,
        "POST",
        "/api/v1/conversations",
        &token,
        Some(json!({"title": "summary parts"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{conv}");
    let cid = conv["id"].as_str().unwrap().to_string();
    let big_result = "x".repeat(5000);
    let big_reasoning = "thinking ".repeat(500);
    let (s, v) = call(
        &app,
        "POST",
        "/api/v1/messages",
        &token,
        Some(json!({
            "id": "heavy1",
            "conversation_id": cid,
            "role": "assistant",
            "sequence": 1,
            "content_json": {"text": "visible answer"},
            "parts_json": [
                {"type": "reasoning", "text": big_reasoning},
                {"type": "tool-call", "toolCallId": "tc1",
                 "toolName": "bash",
                 "args": {"kind": "execute", "title": "Run grep",
                          "input": {"command": "grep -rn x src",
                                    "blob": big_result}},
                 "argsText": big_result,
                 "result": big_result,
                 "status": {"type": "complete"}},
                {"type": "text", "text": "visible answer"},
            ],
            "branch_id": "main",
            "created_at": "2026-12-29T00:00:00Z",
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");

    // Summary page: visible text + tool chip/status kept, heavy
    // bodies stubbed, duplicate content text dropped.
    let (s, page) = call(
        &app,
        "GET",
        &format!("/api/v1/conversations/{cid}/messages?limit=30&parts=summary"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{page}");
    let row = &page["items"][0];
    assert_eq!(row["parts_summary"], true);
    assert_eq!(row["content_json"]["text"], "");
    let parts = row["parts_json"].as_array().unwrap();
    assert!(parts[0]["text"].as_str().unwrap().chars().count() <= 240);
    assert_eq!(parts[0]["_rx_stub"], true);
    assert_eq!(parts[1]["_rx_stub"], true);
    assert!(parts[1].get("result").is_none());
    assert!(parts[1].get("argsText").is_none());
    assert_eq!(parts[1]["args"]["input"]["command"], "grep -rn x src");
    assert!(parts[1]["args"]["input"].get("blob").is_none());
    assert_eq!(parts[2]["text"], "visible answer");
    assert!(page.to_string().len() < 3000, "summary page stays small");

    // Full parts on expand; wrong conversation/message 404.
    let (s, full) = call(
        &app,
        "GET",
        &format!("/api/v1/conversations/{cid}/messages/heavy1/parts"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{full}");
    assert_eq!(
        full["parts_json"][1]["result"].as_str().unwrap().len(),
        5000
    );
    let (s, _) = call(
        &app,
        "GET",
        &format!("/api/v1/conversations/{cid}/messages/nope/parts"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = call(
        &app,
        "GET",
        &format!("/api/v1/conversations/{cid}/messages?parts=bogus"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // Byte budget: many heavy full-parts rows, page keeps the
    // newest within budget (min 6) and reports has_more.
    for i in 2..=20i64 {
        let (s, v) = call(
            &app,
            "POST",
            "/api/v1/messages",
            &token,
            Some(json!({
                "id": format!("heavy{i}"),
                "conversation_id": cid,
                "role": "assistant",
                "sequence": i,
                "content_json": {"text": "a"},
                "parts_json": [{"type": "text", "text": "y".repeat(20000)}],
                "branch_id": "main",
                "created_at": format!("2026-12-29T00:{i:02}:00Z"),
            })),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
    }
    let (s, page) = call(
        &app,
        "GET",
        &format!("/api/v1/conversations/{cid}/messages?limit=30&max_bytes=65536"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{page}");
    let items = page["items"].as_array().unwrap();
    assert!(items.len() >= 6 && items.len() < 20, "{}", items.len());
    assert_eq!(items.last().unwrap()["id"], "heavy20");
    assert_eq!(page["page"]["has_more"], true);
    assert!(page["page"]["next_before"].is_string());
}
