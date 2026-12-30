//! RSI R4 acceptance (VM-verifiable part): sandbox status
//! endpoint reports backend + policy, a required-but-unavailable
//! sandbox is visible as a resolution error (never a silent
//! downgrade), and the executor refuses to prepare a command
//! under that policy. Escape behaviour is the L4 Mac gate
//! (docs/VERIFY.md R4) and is not claimed here.
use axum::{
    body::Body,
    http::{Request, StatusCode},
    Router,
};
use raxor_server::sandbox::{
    ExecutionKind, ExecutionRequest, FsAccess, SandboxExecutor, SandboxPolicy,
};
use raxor_server::{build_state, config::Config, router};
use serde_json::Value;
use std::path::{Path, PathBuf};
use tower::ServiceExt;

async fn setup(sandbox: SandboxPolicy) -> (Router, String, PathBuf) {
    let dir = std::env::temp_dir().join(format!("raxor-r4-{}", raxor_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = Config {
        database_url: format!("sqlite://{}/raxor.db", dir.display()),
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
        sandbox,
        serverless: false,
    };
    let state = build_state(cfg).await.unwrap();
    let token = std::fs::read_to_string(dir.join("lake/bootstrap-api-key.txt"))
        .unwrap()
        .trim()
        .to_string();
    (router(state), token, dir)
}

async fn get_status(app: &Router, token: &str) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("GET")
        .uri("/api/v1/sandbox/status")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn sandbox_status_reports_explicit_none_default() {
    let (app, token, _dir) = setup(SandboxPolicy::default()).await;
    let (status, body) = get_status(&app, &token).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["configured_backend"], "none");
    assert_eq!(body["resolved_backend"], "none");
    assert_eq!(body["require_sandbox"], false);
    assert_eq!(body["network_policy"], "deny");
    assert!(body["quotas"]["cpu_secs"].as_u64().unwrap() > 0);
    assert!(body["escape_gate"]
        .as_str()
        .unwrap()
        .contains("BLOCKED-ON-MAC"));
    let applies = body["applies_to"].as_array().unwrap();
    for kind in ["script_handler", "bash", "mcp_server", "adaptation_test"] {
        assert!(applies.iter().any(|k| k == kind), "{body}");
    }
}

#[tokio::test]
async fn required_sandbox_unavailable_is_visible_and_refuses_execution() {
    let policy = SandboxPolicy::from_lookup(|key| match key {
        "RAXOR_SANDBOX_REQUIRE" => Some("1".to_string()),
        _ => None,
    });
    let (app, token, _dir) = setup(policy.clone()).await;
    let (status, body) = get_status(&app, &token).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["sandbox_required"], true);
    assert!(body["resolved_backend"].is_null(), "{body}");
    assert!(body["resolution_error"]
        .as_str()
        .unwrap()
        .contains("refusing to run unsandboxed"));

    // The executor itself refuses: no command is ever built.
    let err = SandboxExecutor::new(policy)
        .prepare(&ExecutionRequest {
            kind: ExecutionKind::ScriptHandler,
            program: "python3".into(),
            args: vec!["main.py".into()],
            cwd: std::env::temp_dir(),
            env: vec![],
            fs: FsAccess::default(),
            network_declared: false,
            timeout_ms: Some(1000),
            max_output_bytes: Some(1024),
        })
        .err()
        .expect("required sandbox unavailable must refuse");
    assert_eq!(err.code, "sandbox_unavailable");
}
