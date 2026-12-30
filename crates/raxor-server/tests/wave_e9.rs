//! Wave E9 acceptance tests (docs/WAVES.md): ACP v2 gating +
//! capability-gated session/load / session/resume with session/new
//! fallback, proven across a simulated server restart (fresh
//! AppState + fresh fake-agent process on the same durable DB).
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

fn cfg(dir: &std::path::Path) -> Config {
    Config {
        database_url: format!("sqlite://{}/raxor.db", dir.display()),
        lake_dir: dir.join("lake"),
        admin_api_key: None,
        bootstrap_keys_env: None,
        public_origin: None,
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
    }
}

/// Fresh state on `dir` (creating it first time). Calling again on
/// the same dir simulates a server restart: no live ACP handles, the
/// durable acp_sessions row (with its acp_session_id) survives.
async fn boot(dir: &std::path::Path) -> (axum::Router, String) {
    std::fs::create_dir_all(dir).unwrap();
    let state = build_state(cfg(dir)).await.unwrap();
    let token = std::fs::read_to_string(dir.join("lake/bootstrap-api-key.txt"))
        .unwrap()
        .trim()
        .to_string();
    (router(state), token)
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("raxor-e9-{tag}-{}", raxor_core::new_id()))
}

async fn post(app: &axum::Router, uri: &str, token: &str, body: Value) -> (StatusCode, String) {
    let req = Request::builder()
        .method("POST")
        .uri(uri)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .header("accept", "text/event-stream")
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 22)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

async fn run_prompt(
    app: &axum::Router,
    token: &str,
    conv: &str,
    run: &str,
    profile: &str,
) -> (StatusCode, String) {
    let (s, body) = post(
        app,
        "/ag-ui",
        token,
        json!({
            "threadId": conv, "runId": run,
            "messages": [{"id": format!("m-{run}"), "role": "user",
                          "content": "hello again"}],
            "tools": [], "context": [],
            "forwardedProps": {"profileId": profile}
        }),
    )
    .await;
    let text: String = body
        .lines()
        .filter_map(|l| l.strip_prefix("data:"))
        .filter_map(|d| serde_json::from_str::<Value>(d.trim()).ok())
        .filter(|e| e["type"] == "TEXT_MESSAGE_CONTENT")
        .filter_map(|e| e["delta"].as_str().map(|s| s.to_string()))
        .collect();
    (s, if text.is_empty() { body } else { text })
}

/// Register a fake-agent variant (argv) + a profile pointing at it.
async fn add_variant(app: &axum::Router, token: &str, name: &str, args: &[&str]) {
    let (s, b) = post(
        app,
        "/api/v1/agents",
        token,
        json!({"id": format!("fake-{name}"), "name": format!("Fake {name}"),
               "transport": "stdio", "command": fake_bin(),
               "args_json": args, "enabled": 1}),
    )
    .await;
    assert!(s.is_success(), "create agent {name}: {s} {b}");
    let (s, b) = post(
        app,
        "/api/v1/profiles",
        token,
        json!({"id": format!("prof-{name}"), "name": format!("Profile {name}"),
               "agent_id": format!("fake-{name}")}),
    )
    .await;
    assert!(s.is_success(), "create profile {name}: {s} {b}");
}

async fn negotiation(app: &axum::Router, token: &str, conv: &str, profile: &str) -> Value {
    let (s, b) = post(
        app,
        &format!("/api/v1/conversations/{conv}/acp-session"),
        token,
        json!({"profileId": profile}),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "acp-session: {b}");
    let v: Value = serde_json::from_str(&b).unwrap();
    v["state"]["acp"]["negotiation"].clone()
}

#[tokio::test]
async fn restart_resumes_when_advertised() {
    let dir = temp_dir("resume");
    let (app, token) = boot(&dir).await;
    let (s, text) = run_prompt(&app, &token, "conv-e9", "run-1", "default").await;
    assert_eq!(s, StatusCode::OK, "{text}");
    assert!(text.contains("Hello from fake"), "{text}");
    assert!(
        !text.contains("Session resumed"),
        "first run is new: {text}"
    );
    let neg = negotiation(&app, &token, "conv-e9", "default").await;
    assert_eq!(neg["sessionSetup"], "new", "{neg}");
    assert_eq!(neg["requestedProtocolVersion"], 1);
    assert_eq!(neg["negotiatedProtocolVersion"], 1);
    assert_eq!(neg["loadSession"], true);
    assert_eq!(neg["resume"], true);

    // Restart: fresh state/process, same DB. Prior acp_session_id is
    // durable, agent advertises resume => session/resume, same id.
    drop(app);
    let (app, token) = boot(&dir).await;
    let (s, text) = run_prompt(&app, &token, "conv-e9", "run-2", "default").await;
    assert_eq!(s, StatusCode::OK, "{text}");
    assert!(
        text.contains("Session resumed (fake-session-1)"),
        "resume path taken: {text}"
    );
    let neg = negotiation(&app, &token, "conv-e9", "default").await;
    assert_eq!(neg["sessionSetup"], "resume", "{neg}");
    assert_eq!(neg["priorSessionId"], "fake-session-1");
    assert_eq!(neg["fallbacks"], json!([]));
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn restart_loads_when_only_load_advertised() {
    let dir = temp_dir("load");
    let (app, token) = boot(&dir).await;
    add_variant(&app, &token, "loadonly", &["--caps=load"]).await;
    let (s, text) = run_prompt(&app, &token, "conv-load", "run-1", "prof-loadonly").await;
    assert_eq!(s, StatusCode::OK, "{text}");
    drop(app);
    let (app, token) = boot(&dir).await;
    let (s, text) = run_prompt(&app, &token, "conv-load", "run-2", "prof-loadonly").await;
    assert_eq!(s, StatusCode::OK, "{text}");
    assert!(
        text.contains("Session loaded (fake-session-1)"),
        "load path taken: {text}"
    );
    // Load history replay is folded into state only: it must not
    // surface as new assistant text in the run.
    assert!(
        !text.contains("Loaded history replay"),
        "replay leaked into run text: {text}"
    );
    let neg = negotiation(&app, &token, "conv-load", "prof-loadonly").await;
    assert_eq!(neg["sessionSetup"], "load", "{neg}");
    assert_eq!(neg["resume"], false);
    assert_eq!(neg["loadSession"], true);
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn restart_falls_back_to_new_without_capability() {
    let dir = temp_dir("nocaps");
    let (app, token) = boot(&dir).await;
    add_variant(&app, &token, "nocaps", &["--caps=none"]).await;
    let (s, _) = run_prompt(&app, &token, "conv-none", "run-1", "prof-nocaps").await;
    assert_eq!(s, StatusCode::OK);
    drop(app);
    let (app, token) = boot(&dir).await;
    let (s, text) = run_prompt(&app, &token, "conv-none", "run-2", "prof-nocaps").await;
    assert_eq!(s, StatusCode::OK, "{text}");
    assert!(text.contains("Hello from fake"), "{text}");
    assert!(!text.contains("Session resumed"), "{text}");
    assert!(!text.contains("Session loaded"), "{text}");
    let neg = negotiation(&app, &token, "conv-none", "prof-nocaps").await;
    assert_eq!(neg["sessionSetup"], "new", "{neg}");
    assert_eq!(neg["loadSession"], false);
    assert_eq!(neg["resume"], false);
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn restart_falls_back_when_agent_forgot_session() {
    let dir = temp_dir("reject");
    let (app, token) = boot(&dir).await;
    add_variant(
        &app,
        &token,
        "forgetful",
        &["--caps=both", "--reject-resume", "--reject-load"],
    )
    .await;
    let (s, _) = run_prompt(&app, &token, "conv-rej", "run-1", "prof-forgetful").await;
    assert_eq!(s, StatusCode::OK);
    drop(app);
    let (app, token) = boot(&dir).await;
    // Advertised resume+load both error: run still succeeds via
    // session/new, with both fallbacks recorded.
    let (s, text) = run_prompt(&app, &token, "conv-rej", "run-2", "prof-forgetful").await;
    assert_eq!(s, StatusCode::OK, "{text}");
    assert!(text.contains("Hello from fake"), "{text}");
    let neg = negotiation(&app, &token, "conv-rej", "prof-forgetful").await;
    assert_eq!(neg["sessionSetup"], "new", "{neg}");
    let methods: Vec<&str> = neg["fallbacks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f["method"].as_str())
        .collect();
    assert_eq!(methods, vec!["session/resume", "session/load"], "{neg}");
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn v2_answer_to_v1_offer_is_rejected() {
    let dir = temp_dir("v2");
    let (app, token) = boot(&dir).await;
    add_variant(&app, &token, "v2only", &["--protocol=2"]).await;
    let (s, body) = run_prompt(&app, &token, "conv-v2", "run-1", "prof-v2only").await;
    assert_ne!(s, StatusCode::OK, "v2 must not be accepted: {body}");
    assert!(body.contains("unsupported ACP protocolVersion 2"), "{body}");
    std::fs::remove_dir_all(&dir).ok();
}
