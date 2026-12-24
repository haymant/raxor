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
            ("access-control-request-headers", "authorization,content-type"),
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
    assert!(!raxor_server::origin_allowed("http://127.0.0.1.evil.com", &[]));
    assert!(raxor_server::origin_allowed("http://[::1]:5173", &[]));
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn cors_public_origin_allowlist() {
    let (app, _token, dir) =
        setup_with_origin(Some("https://chat.example.com, https://admin.example.com/".into()))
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
    let msgs = get_json(
        &app,
        "/api/v1/messages?conversation_id=conv-att-1",
        &token,
    )
    .await;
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
