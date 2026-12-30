//! Group 2 (LI accepted WAVES defaults 2026-12-24): B6 usage ledger,
//! B7 prompt library, D4 git-status, D6 profile/policy editor scopes.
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
    let dir = std::env::temp_dir().join(format!("raxor-g2-{}", raxor_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = Config {
        database_url: format!("sqlite://{}/test.db", dir.display()),
        lake_dir: dir.join("lake"),
        admin_api_key: Some("test-admin-key".into()),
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
    token: Option<&str>,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> (StatusCode, String) {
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
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 24)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

async fn get_json(app: &axum::Router, uri: &str, token: &str) -> Value {
    let (s, b) = req(app, "GET", uri, Some(token), &[], None).await;
    assert_eq!(s, StatusCode::OK, "GET {uri}: {b}");
    serde_json::from_str(&b).unwrap()
}

async fn send_prompt(app: &axum::Router, token: &str, conv: &str, run: &str, text: &str) {
    let (s, b) = req(
        app,
        "POST",
        "/ag-ui",
        Some(token),
        &[],
        Some(json!({
            "threadId": conv, "runId": run,
            "messages": [{"id": format!("m-{run}"), "role": "user",
                          "content": text}],
            "tools": [], "context": [], "forwardedProps": {}
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert!(b.contains("RUN_FINISHED"), "{b}");
}

// ---- B6: usage ledger ----

#[tokio::test]
async fn b6_usage_fold_idempotent_and_totals() {
    let (state, app, token, dir) = setup().await;
    let pool = &state.pool;
    let upd = |used: i64, amount: f64| {
        json!({"sessionUpdate": "usage_update", "used": used, "size": 200000,
               "cost": {"amount": amount, "currency": "USD"}})
    };
    // Same triple folded twice (replay) inserts once; a changed triple
    // inserts; the first triple again after a change is a new row.
    assert_eq!(
        raxor_server::bridge::record_usage_event(
            pool,
            "run-a",
            "conv-u",
            "sess-1",
            &upd(100, 0.01)
        )
        .await,
        1
    );
    assert_eq!(
        raxor_server::bridge::record_usage_event(
            pool,
            "run-a",
            "conv-u",
            "sess-1",
            &upd(100, 0.01)
        )
        .await,
        0,
        "idempotent fold: replay of latest triple"
    );
    assert_eq!(
        raxor_server::bridge::record_usage_event(
            pool,
            "run-a",
            "conv-u",
            "sess-1",
            &upd(120, 0.015)
        )
        .await,
        1
    );
    // Second run: cumulative cost keeps rising from the baseline.
    assert_eq!(
        raxor_server::bridge::record_usage_event(
            pool,
            "run-b",
            "conv-u",
            "sess-1",
            &upd(150, 0.02)
        )
        .await,
        1
    );
    // Non-usage updates and empty usage never fabricate rows.
    assert_eq!(
        raxor_server::bridge::record_usage_event(
            pool,
            "run-b",
            "conv-u",
            "sess-1",
            &json!({"sessionUpdate": "plan", "entries": []})
        )
        .await,
        0
    );
    assert_eq!(
        raxor_server::bridge::record_usage_event(
            pool,
            "run-b",
            "conv-u",
            "sess-1",
            &json!({"sessionUpdate": "usage_update"})
        )
        .await,
        0
    );

    let totals = get_json(&app, "/api/v1/conversations/conv-u/usage", &token).await;
    assert_eq!(totals["events"], 3, "{totals}");
    assert_eq!(totals["run_count"], 2);
    assert_eq!(totals["latest"]["used"], 150);
    assert_eq!(totals["latest"]["size"], 200000);
    // Cost total telescopes: 0.015 (run-a) + 0.005 delta (run-b) = 0.02,
    // never the snapshot sum 0.035. No pricing table involved.
    let cost_total = totals["cost_totals"][0]["amount"].as_f64().unwrap();
    assert!((cost_total - 0.02).abs() < 1e-9, "{totals}");
    assert_eq!(totals["cost_totals"][0]["currency"], "USD");
    let run_a = &totals["runs"][0];
    assert_eq!(run_a["used"], 120);
    assert_eq!(run_a["events"], 2);
    let run_b = &totals["runs"][1];
    assert_eq!(run_b["used_delta"], 30);
    let delta_b = run_b["cost_delta"]["amount"].as_f64().unwrap();
    assert!((delta_b - 0.005).abs() < 1e-9, "{run_b}");

    // Run endpoint + raw ledger list.
    // run-b has no runs-table row in this unit fold, so the run
    // endpoint 404s; conversation totals above are the ledger view.
    // (End-to-end run rows: fake-agent test below.)
    let (s, _) = req(
        &app,
        "GET",
        "/api/v1/runs/run-b/usage",
        Some(&token),
        &[],
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let rows = get_json(&app, "/api/v1/usage-events?conversation_id=conv-u", &token).await;
    assert_eq!(rows["items"].as_array().unwrap().len(), 3);
    assert_eq!(rows["items"][0]["reported_json"]["used"], 100);
    // Empty conversation: zero totals, not an error.
    let empty = get_json(&app, "/api/v1/conversations/nope/usage", &token).await;
    assert_eq!(empty["events"], 0);
    assert_eq!(empty["run_count"], 0);
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn b6_fake_agent_usage_recorded_per_run() {
    let (_state, app, token, dir) = setup().await;
    // Fake agent reports used=42000 size=200000 cost USD 0.0123 per prompt.
    send_prompt(&app, &token, "conv-fake-usage", "run-u1", "hello").await;
    send_prompt(&app, &token, "conv-fake-usage", "run-u2", "again").await;
    let totals = get_json(&app, "/api/v1/conversations/conv-fake-usage/usage", &token).await;
    assert_eq!(totals["run_count"], 2, "{totals}");
    assert_eq!(totals["latest"]["used"], 42000);
    assert_eq!(totals["latest"]["size"], 200000);
    // Second run re-reports the same cumulative cost: delta 0, total
    // stays the reported 0.0123 (snapshots are not summed).
    let cost_total = totals["cost_totals"][0]["amount"].as_f64().unwrap();
    assert!((cost_total - 0.0123).abs() < 1e-9, "{totals}");
    let run = get_json(&app, "/api/v1/runs/run-u2/usage", &token).await;
    assert_eq!(run["run"]["used"], 42000, "{run}");
    assert_eq!(run["run"]["cost"]["amount"].as_f64().unwrap(), 0.0123);
    std::fs::remove_dir_all(&dir).ok();
}

// ---- B7: prompt library ----

#[tokio::test]
async fn b7_saved_prompts_crud_per_owner_no_sharing() {
    let (_state, app, token, dir) = setup().await;
    // Create (owner spoof in body must be ignored).
    let (s, b) = req(
        &app,
        "POST",
        "/api/v1/saved-prompts",
        Some(&token),
        &[],
        Some(json!({"title": "Review checklist",
                    "body": "Review the diff for risks",
                    "owner_id": "someone-else"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let created: Value = serde_json::from_str(&b).unwrap();
    let id = created["id"].as_str().unwrap().to_string();
    assert_eq!(created["owner_id"], "bootstrap", "{created}");
    let (s, _) = req(
        &app,
        "POST",
        "/api/v1/saved-prompts",
        Some(&token),
        &[],
        Some(json!({"title": "Standup", "body": "Summarize yesterday"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    // Validation.
    let (s, _) = req(
        &app,
        "POST",
        "/api/v1/saved-prompts",
        Some(&token),
        &[],
        Some(json!({"title": " ", "body": "x"})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // List + search (title and body, case-insensitive).
    let list = get_json(&app, "/api/v1/saved-prompts", &token).await;
    assert_eq!(list["items"].as_array().unwrap().len(), 2, "{list}");
    let found = get_json(&app, "/api/v1/saved-prompts?q=DIFF", &token).await;
    assert_eq!(found["items"].as_array().unwrap().len(), 1);
    assert_eq!(found["items"][0]["title"], "Review checklist");
    let found = get_json(&app, "/api/v1/saved-prompts?q=standup", &token).await;
    assert_eq!(found["items"].as_array().unwrap().len(), 1);

    // Patch + get.
    let (s, b) = req(
        &app,
        "PATCH",
        &format!("/api/v1/saved-prompts/{id}"),
        Some(&token),
        &[],
        Some(json!({"body": "Review the diff for risks and tests"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert!(b.contains("risks and tests"), "{b}");

    // Another owner's key: list is empty, direct access 404s
    // (no sharing, no existence leak), delete 404s.
    let (s, b) = req(
        &app,
        "POST",
        "/api/v1/api-keys",
        Some(&token),
        &[],
        Some(json!({"name": "other", "scopes": ["read", "run"]})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let other: Value = serde_json::from_str(&b).unwrap();
    let other_token = other["token"].as_str().unwrap().to_string();
    let list = get_json(&app, "/api/v1/saved-prompts", &other_token).await;
    assert_eq!(list["items"].as_array().unwrap().len(), 0, "{list}");
    for method in ["GET", "DELETE"] {
        let (s, _) = req(
            &app,
            method,
            &format!("/api/v1/saved-prompts/{id}"),
            Some(&other_token),
            &[],
            None,
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{method} other owner");
    }
    let (s, _) = req(
        &app,
        "PATCH",
        &format!("/api/v1/saved-prompts/{id}"),
        Some(&other_token),
        &[],
        Some(json!({"title": "hijack"})),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // Owner delete works; then it's gone.
    let (s, _) = req(
        &app,
        "DELETE",
        &format!("/api/v1/saved-prompts/{id}"),
        Some(&token),
        &[],
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = req(
        &app,
        "GET",
        &format!("/api/v1/saved-prompts/{id}"),
        Some(&token),
        &[],
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    std::fs::remove_dir_all(&dir).ok();
}

// ---- D4: git-status endpoint ----

fn git(dir: &std::path::Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "raxor-test")
        .env("GIT_AUTHOR_EMAIL", "test@raxor.local")
        .env("GIT_COMMITTER_NAME", "raxor-test")
        .env("GIT_COMMITTER_EMAIL", "test@raxor.local")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn d4_git_status_clean_dirty_branch_cache_and_bound_root() {
    let (_state, app, token, dir) = setup().await;
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("a.txt"), "hello\n").unwrap();
    git(&repo, &["add", "a.txt"]);
    git(&repo, &["commit", "-m", "init"]);

    let (s, b) = req(
        &app,
        "POST",
        "/api/v1/workspaces",
        Some(&token),
        &[],
        Some(json!({"name": "repo", "root_path": repo.to_string_lossy()})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let ws: Value = serde_json::from_str(&b).unwrap();
    let ws_id = ws["id"].as_str().unwrap().to_string();
    assert_eq!(ws["vcs_kind"], "git");

    // Clean repo: branch/head from host git, not derived history.
    let clean = get_json(
        &app,
        &format!("/api/v1/workspaces/{ws_id}/git-status"),
        &token,
    )
    .await;
    assert_eq!(clean["is_git"], true, "{clean}");
    assert_eq!(clean["branch"], "main");
    assert_eq!(clean["dirty"], false);
    assert_eq!(clean["entries"], 0);
    assert!(clean["head"].as_str().unwrap().len() >= 40, "{clean}");
    assert_eq!(clean["cached"], false);

    // Dirty it: modified tracked + untracked. Immediate re-read is
    // the cached clean answer; fresh=1 sees the dirty tree.
    std::fs::write(repo.join("a.txt"), "changed\n").unwrap();
    std::fs::write(repo.join("new.txt"), "new\n").unwrap();
    let cached = get_json(
        &app,
        &format!("/api/v1/workspaces/{ws_id}/git-status"),
        &token,
    )
    .await;
    assert_eq!(cached["cached"], true, "{cached}");
    assert_eq!(cached["dirty"], false, "cache serves the prior read");
    let dirty = get_json(
        &app,
        &format!("/api/v1/workspaces/{ws_id}/git-status?fresh=1"),
        &token,
    )
    .await;
    assert_eq!(dirty["dirty"], true, "{dirty}");
    assert_eq!(dirty["unstaged"], 1);
    assert_eq!(dirty["untracked"], 1);
    assert_eq!(dirty["branch"], "main");

    // Bound-root checked: paths outside the workspace are rejected,
    // relative traversal and absolute alike.
    for path in ["../", "/etc", "a.txt/../../.."] {
        let (s, b) = req(
            &app,
            "GET",
            &format!(
                "/api/v1/workspaces/{ws_id}/git-status?path={}",
                urlencoding(path)
            ),
            Some(&token),
            &[],
            None,
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "path {path}: {b}");
    }
    // Subdir inside the bound root is fine and pathspec-limited.
    std::fs::create_dir_all(repo.join("sub")).unwrap();
    let sub = get_json(
        &app,
        &format!("/api/v1/workspaces/{ws_id}/git-status?path=sub&fresh=1"),
        &token,
    )
    .await;
    assert_eq!(sub["is_git"], true, "{sub}");
    assert_eq!(sub["entries"], 0, "entries limited to bound subdir: {sub}");

    // Worktree: bound root becomes the worktree, branch follows it.
    let (s, b) = req(
        &app,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/worktrees"),
        Some(&token),
        &[],
        Some(json!({"branch": "feature-x"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let wt: Value = serde_json::from_str(&b).unwrap();
    let wt_id = wt["id"].as_str().unwrap().to_string();
    let wt_status = get_json(
        &app,
        &format!("/api/v1/workspaces/{ws_id}/git-status?worktree_id={wt_id}&fresh=1"),
        &token,
    )
    .await;
    assert_eq!(wt_status["branch"], "feature-x", "{wt_status}");
    assert_eq!(wt_status["worktree_id"], wt_id);
    // A worktree id that does not belong to this workspace 404s.
    let (s, _) = req(
        &app,
        "GET",
        &format!("/api/v1/workspaces/{ws_id}/git-status?worktree_id=nope"),
        Some(&token),
        &[],
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // Non-git workspace: 200 is_git=false (projection falls back).
    let plain = dir.join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let (s, b) = req(
        &app,
        "POST",
        "/api/v1/workspaces",
        Some(&token),
        &[],
        Some(json!({"name": "plain", "root_path": plain.to_string_lossy()})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let plain_id = serde_json::from_str::<Value>(&b).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    // Note: plain/ sits inside dir/, which is not a git repo.
    let status = get_json(
        &app,
        &format!("/api/v1/workspaces/{plain_id}/git-status?fresh=1"),
        &token,
    )
    .await;
    assert_eq!(status["is_git"], false, "{status}");
    std::fs::remove_dir_all(&dir).ok();
}

fn urlencoding(s: &str) -> String {
    s.replace('%', "%25")
        .replace('/', "%2F")
        .replace('.', "%2E")
}

// ---- D6: profile/policy editor scopes + revisions ----

async fn make_key(app: &axum::Router, admin_token: &str, scopes: &[&str]) -> String {
    let (s, b) = req(
        app,
        "POST",
        "/api/v1/api-keys",
        Some(admin_token),
        &[],
        Some(json!({"name": format!("key-{}", scopes.join("-")), "scopes": scopes})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    serde_json::from_str::<Value>(&b).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn d6_profile_run_scope_policy_approve_scope_new_revisions() {
    let (_state, app, token, dir) = setup().await;
    // A run first, so we can prove old runs keep their revision.
    send_prompt(&app, &token, "conv-d6", "run-d6", "hello").await;
    let run_before = get_json(&app, "/api/v1/runs/run-d6", &token).await;
    let profile_before = get_json(&app, "/api/v1/profiles/default", &token).await;
    assert_eq!(
        run_before["profile_revision"], profile_before["revision"],
        "{run_before} vs {profile_before}"
    );

    let run_key = make_key(&app, &token, &["read", "run"]).await;
    let approve_key = make_key(&app, &token, &["read", "approve"]).await;

    // Profile edit: run scope suffices, creates a new revision.
    let (s, b) = req(
        &app,
        "PATCH",
        "/api/v1/profiles/default",
        Some(&run_key),
        &[],
        Some(json!({"model_id": "fake-model-x"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let saved: Value = serde_json::from_str(&b).unwrap();
    assert_eq!(
        saved["revision"].as_i64().unwrap(),
        profile_before["revision"].as_i64().unwrap() + 1
    );
    assert_eq!(saved["model_id"], "fake-model-x");
    // Old run unchanged.
    let run_after = get_json(&app, "/api/v1/runs/run-d6", &token).await;
    assert_eq!(
        run_after["profile_revision"],
        run_before["profile_revision"]
    );

    // Policy edit: run scope is NOT enough (403), approve scope is.
    let rules = json!({"readOnly": "allow", "mutating": "approval",
                       "shell": "deny", "network": "approval",
                       "extraDir": "approval"});
    let (s, b) = req(
        &app,
        "PATCH",
        "/api/v1/approval-policies/default",
        Some(&run_key),
        &[],
        Some(json!({"rules": rules})),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{b}");
    let policy_before = get_json(&app, "/api/v1/approval-policies/default", &token).await;
    let (s, b) = req(
        &app,
        "PATCH",
        "/api/v1/approval-policies/default",
        Some(&approve_key),
        &[],
        Some(json!({"rules": rules})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let saved: Value = serde_json::from_str(&b).unwrap();
    assert_eq!(
        saved["revision"].as_i64().unwrap(),
        policy_before["revision"].as_i64().unwrap() + 1
    );
    assert_eq!(saved["rules_json"]["shell"], "deny", "{saved}");
    // Previous policy revision retained verbatim.
    let all = get_json(&app, "/api/v1/approval-policies?all=1", &token).await;
    let old = all["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "default" && p["revision"] == policy_before["revision"])
        .expect("old policy revision retained");
    assert_eq!(old["rules_json"]["shell"], "approval", "{old}");

    // Invalid rules rejected, no revision created.
    let (s, _) = req(
        &app,
        "PATCH",
        "/api/v1/approval-policies/default",
        Some(&approve_key),
        &[],
        Some(json!({"rules": {"shell": "sometimes"}})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = req(
        &app,
        "PATCH",
        "/api/v1/approval-policies/default",
        Some(&approve_key),
        &[],
        Some(json!({"rules": {"bogus": "allow"}})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let policy_now = get_json(&app, "/api/v1/approval-policies/default", &token).await;
    assert_eq!(policy_now["revision"], saved["revision"]);

    // API-key list is admin-only and never carries hashes/tokens.
    let (s, _) = req(&app, "GET", "/api/v1/api-keys", Some(&run_key), &[], None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let keys = get_json(&app, "/api/v1/api-keys", &token).await;
    let text = keys.to_string();
    assert!(!text.contains("token_hash"), "{text}");
    assert!(keys["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|k| { k.get("id").is_some() && k.get("scopes_json").is_some() }));
    std::fs::remove_dir_all(&dir).ok();
}
