//! Group 4 (LI accepted WAVES defaults 2026-12-24): C1 message
//! edit/branching, D5 Petri subagent substitution (UI-side; cargo
//! covers the branch/session semantics here).
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use raxor_server::{build_state, config::Config, router, AppState};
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

async fn setup() -> (AppState, axum::Router, String, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("raxor-g4-{}", raxor_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = Config {
        database_url: format!("sqlite://{}/test.db", dir.display()),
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
    };
    let state = build_state(cfg).await.unwrap();
    let token = std::fs::read_to_string(dir.join("lake/bootstrap-api-key.txt"))
        .unwrap()
        .trim()
        .to_string();
    (state.clone(), router(state), token, dir)
}

async fn req(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, String) {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"));
    let body = match body {
        Some(v) => {
            b = b.header("content-type", "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let res = app.clone().oneshot(b.body(body).unwrap()).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 24)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

async fn run_ag_ui(app: &axum::Router, token: &str, input: Value) -> String {
    let (s, b) = req(app, "POST", "/ag-ui", token, Some(input)).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert!(b.contains("RUN_FINISHED"), "{b}");
    b
}

async fn items(app: &axum::Router, token: &str, uri: &str) -> Vec<Value> {
    let (s, b) = req(app, "GET", uri, token, None).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let v: Value = serde_json::from_str(&b).unwrap();
    v["items"].as_array().cloned().unwrap_or_default()
}

async fn messages(app: &axum::Router, token: &str, conv: &str) -> Vec<Value> {
    let mut rows = items(
        app,
        token,
        &format!("/api/v1/messages?conversation_id={conv}"),
    )
    .await;
    rows.sort_by_key(|r| r["sequence"].as_i64().unwrap_or(0));
    rows
}

fn agui(conv: &str, run: &str, msgs: Value, forwarded: Value) -> Value {
    json!({"threadId": conv, "runId": run, "messages": msgs,
           "tools": [], "context": [], "forwardedProps": forwarded})
}

#[tokio::test]
async fn c1_edit_forks_branch_original_retained_session_resumed() {
    let (_state, app, token, _dir) = setup().await;
    let conv = "conv-c1";
    run_ag_ui(
        &app,
        &token,
        agui(
            conv,
            "run-c1-1",
            json!([{"id": "u1", "role": "user", "content": "first original"}]),
            json!({}),
        ),
    )
    .await;
    let rows = messages(&app, &token, conv).await;
    let a1 = rows[1]["id"].as_str().unwrap().to_string();
    run_ag_ui(
        &app,
        &token,
        agui(
            conv,
            "run-c1-2",
            json!([{"id": "u1", "role": "user", "content": "first original"},
                   {"id": a1, "role": "assistant", "content": "reply"},
                   {"id": "u2", "role": "user", "content": "second original"}]),
            json!({}),
        ),
    )
    .await;
    let rows = messages(&app, &token, conv).await;
    assert_eq!(rows.len(), 4, "{rows:?}");
    assert_eq!(rows[0]["branch_id"], "main");
    assert_eq!(rows[1]["parent_message_id"], "u1");
    assert_eq!(rows[2]["parent_message_id"], a1.as_str());

    // Edit u2 -> fork branch-b; fake advertises resume, so the fork
    // session resumes the source session (labelled, fidelity caveat).
    let body = run_ag_ui(
        &app,
        &token,
        agui(
            conv,
            "run-c1-3",
            json!([{"id": "u1", "role": "user", "content": "first original"},
                   {"id": a1, "role": "assistant", "content": "reply"},
                   {"id": "u2e", "role": "user", "content": "second edited"}]),
            json!({"branchFork": {"editedFromMessageId": "u2",
                                  "branchId": "branch-b",
                                  "parentMessageId": a1}}),
        ),
    )
    .await;
    assert!(body.contains("raxor.branch"), "{body}");
    assert!(body.contains("resumed"), "{body}");
    assert!(body.contains("Session resumed"), "{body}");

    let rows = messages(&app, &token, conv).await;
    assert_eq!(rows.len(), 6, "original branch retained: {rows:?}");
    let edited = rows.iter().find(|r| r["id"] == "u2e").unwrap();
    assert_eq!(edited["branch_id"], "branch-b");
    assert_eq!(edited["parent_message_id"], a1.as_str());
    assert_eq!(edited["edited_from_message_id"], "u2");
    assert_eq!(edited["content_json"]["text"], "second edited");
    let original = rows.iter().find(|r| r["id"] == "u2").unwrap();
    assert_eq!(original["branch_id"], "main");
    assert_eq!(original["content_json"]["text"], "second original");
    let fork_assistant = rows.last().unwrap();
    assert_eq!(fork_assistant["role"], "assistant");
    assert_eq!(fork_assistant["branch_id"], "branch-b");
    assert_eq!(fork_assistant["parent_message_id"], "u2e");

    let runs = items(
        &app,
        &token,
        &format!("/api/v1/runs?conversation_id={conv}"),
    )
    .await;
    let fork_run = runs.iter().find(|r| r["id"] == "run-c1-3").unwrap();
    assert_eq!(fork_run["branch_id"], "branch-b");
    assert_eq!(fork_run["parent_message_id"], a1.as_str());
    assert_eq!(fork_run["edited_from_message_id"], "u2");
    assert_eq!(fork_run["branch_session_mode"], "resumed");

    // Active head/branch follow the fork; per-branch session records.
    let (s, b) = req(
        &app,
        "GET",
        &format!("/api/v1/conversations/{conv}"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let conv_row: Value = serde_json::from_str(&b).unwrap();
    assert_eq!(conv_row["active_branch_id"], "branch-b");
    assert_eq!(
        conv_row["active_head_message_id"],
        fork_assistant["id"].clone()
    );
    let sessions = items(
        &app,
        &token,
        &format!("/api/v1/sessions?conversation_id={conv}"),
    )
    .await;
    assert!(
        sessions.iter().any(|s| s["branch_id"] == "branch-b"
            && s["forked_from_message_id"] == "u2"
            && s["seed_mode"] == "resumed"),
        "{sessions:?}"
    );
    assert!(
        sessions.iter().any(|s| s["branch_id"] == "main"),
        "{sessions:?}"
    );

    // Continuing the original branch (visible path ids) stays on main
    // and reuses its session, not the fork's.
    run_ag_ui(
        &app,
        &token,
        agui(
            conv,
            "run-c1-4",
            json!([{"id": "u1", "role": "user", "content": "first original"},
                   {"id": a1, "role": "assistant", "content": "reply"},
                   {"id": "u2", "role": "user", "content": "second original"},
                   {"id": "u3", "role": "user", "content": "third on main"}]),
            json!({}),
        ),
    )
    .await;
    let rows = messages(&app, &token, conv).await;
    let u3 = rows.iter().find(|r| r["id"] == "u3").unwrap();
    assert_eq!(u3["branch_id"], "main", "{u3:?}");
}

#[tokio::test]
async fn c1_fork_without_load_resume_seeds_labelled_history() {
    let (_state, app, token, _dir) = setup().await;
    // Agent variant advertising neither load nor resume.
    let (s, b) = req(
        &app,
        "POST",
        "/api/v1/agents",
        &token,
        Some(json!({"id": "fake-none", "name": "Fake no caps",
                    "command": fake_bin(), "args_json": ["--caps=none"]})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let (s, b) = req(
        &app,
        "POST",
        "/api/v1/profiles",
        &token,
        Some(json!({"id": "none-profile", "name": "No caps",
                    "agent_id": "fake-none"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");

    let conv = "conv-c1-seed";
    let fwd = json!({"profileId": "none-profile"});
    run_ag_ui(
        &app,
        &token,
        agui(
            conv,
            "run-seed-1",
            json!([{"id": "u1", "role": "user", "content": "alpha original"}]),
            fwd.clone(),
        ),
    )
    .await;
    let rows = messages(&app, &token, conv).await;
    let a1 = rows[1]["id"].as_str().unwrap().to_string();
    run_ag_ui(
        &app,
        &token,
        agui(
            conv,
            "run-seed-2",
            json!([{"id": "u1", "role": "user", "content": "alpha original"},
                   {"id": a1, "role": "assistant", "content": "reply"},
                   {"id": "u2", "role": "user", "content": "beta original"}]),
            fwd.clone(),
        ),
    )
    .await;

    let mut fork_fwd = fwd.clone();
    fork_fwd["branchFork"] = json!({"editedFromMessageId": "u2",
                                    "branchId": "branch-seed",
                                    "parentMessageId": a1});
    let body = run_ag_ui(
        &app,
        &token,
        agui(
            conv,
            "run-seed-3",
            json!([{"id": "u1", "role": "user", "content": "alpha original"},
                   {"id": a1, "role": "assistant", "content": "reply"},
                   {"id": "u2e", "role": "user", "content": "beta edited"}]),
            fork_fwd,
        ),
    )
    .await;
    // Seed reached the agent; label is honest (summary, not session).
    assert!(body.contains("Branch seed received"), "{body}");
    assert!(body.contains("seeded-history"), "{body}");
    assert!(!body.contains("Session resumed"), "{body}");

    let runs = items(
        &app,
        &token,
        &format!("/api/v1/runs?conversation_id={conv}"),
    )
    .await;
    let fork_run = runs.iter().find(|r| r["id"] == "run-seed-3").unwrap();
    assert_eq!(fork_run["branch_session_mode"], "seeded-history");
    let sessions = items(
        &app,
        &token,
        &format!("/api/v1/sessions?conversation_id={conv}"),
    )
    .await;
    assert!(
        sessions
            .iter()
            .any(|s| s["branch_id"] == "branch-seed" && s["seed_mode"] == "seeded-history"),
        "{sessions:?}"
    );
    // Seed is not persisted as a user message; original retained.
    let rows = messages(&app, &token, conv).await;
    assert_eq!(rows.len(), 6, "{rows:?}");
    assert!(rows.iter().all(|r| !r["content_json"]["text"]
        .as_str()
        .unwrap_or("")
        .contains("raxor branch seed")));
}

#[tokio::test]
async fn c1_invalid_fork_rejected() {
    let (_state, app, token, _dir) = setup().await;
    let conv = "conv-c1-bad";
    run_ag_ui(
        &app,
        &token,
        agui(
            conv,
            "run-bad-1",
            json!([{"id": "u1", "role": "user", "content": "hello"}]),
            json!({}),
        ),
    )
    .await;
    // Edited message not in conversation.
    let (s, b) = req(
        &app,
        "POST",
        "/ag-ui",
        &token,
        Some(agui(
            conv,
            "run-bad-2",
            json!([{"id": "u1e", "role": "user", "content": "edited"}]),
            json!({"branchFork": {"editedFromMessageId": "nope",
                                  "branchId": "branch-x"}}),
        )),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{b}");
    // Parent mismatch.
    let (s, b) = req(
        &app,
        "POST",
        "/ag-ui",
        &token,
        Some(agui(
            conv,
            "run-bad-3",
            json!([{"id": "u1e", "role": "user", "content": "edited"}]),
            json!({"branchFork": {"editedFromMessageId": "u1",
                                  "branchId": "branch-x",
                                  "parentMessageId": "wrong-parent"}}),
        )),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{b}");
    // No fork rows were written.
    let rows = messages(&app, &token, conv).await;
    assert_eq!(rows.len(), 2, "{rows:?}");
}
