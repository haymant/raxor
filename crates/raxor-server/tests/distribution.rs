//! Distribution setup (docs/DISTRIBUTION.md): declarative config
//! preview/apply, dedupe, changed, conflict parking + resolve
//! (keep/replace/rename), removed, and delegate activation into
//! the MCP-apps and handler registries.
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use raxor_server::{build_state, config::Config, router};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tower::ServiceExt;

fn cfg_for(dir: &Path) -> Config {
    Config {
        database_url: format!("sqlite://{}/lake/raxor.db", dir.display()),
        lake_dir: dir.join("lake"),
        admin_api_key: None,
        bootstrap_keys_env: None,
        public_origin: None,
        bind: "127.0.0.1:0".into(),
        fake_agent_bin: "raxor-fake-agent".into(),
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
    }
}

async fn setup() -> (axum::Router, String, PathBuf) {
    let dir = std::env::temp_dir().join(format!("raxor-dist-{}", raxor_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let state = build_state(cfg_for(&dir)).await.unwrap();
    let token = std::fs::read_to_string(dir.join("lake/bootstrap-api-key.txt"))
        .unwrap()
        .trim()
        .to_string();
    (router(state), token, dir)
}

async fn call(
    app: &axum::Router,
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
    let bytes = axum::body::to_bytes(res.into_body(), 8 << 20)
        .await
        .unwrap();
    let v: Value =
        serde_json::from_slice(&bytes).unwrap_or(json!({"raw": String::from_utf8_lossy(&bytes)}));
    (status, v)
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@localhost")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@localhost")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn repo(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-b", "main"]);
    dir.to_path_buf()
}
fn commit(dir: &Path, msg: &str) -> String {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}
fn skill_md(name: &str, body: &str) -> String {
    format!("---\nname: {name}\ndescription: {name} skill\n---\n{body}\n")
}

fn entry<'a>(reg: &'a Value, kind: &str, name: &str, status: &str) -> Option<&'a Value> {
    reg["entries"].as_array()?.iter().find(|e| {
        e["kind"].as_str() == Some(kind)
            && e["name"].as_str() == Some(name)
            && e["status"].as_str() == Some(status)
    })
}

#[tokio::test]
async fn preview_apply_conflict_resolve_and_delegates() {
    let (app, token, dir) = setup().await;
    // Skills repo A + conflicting repo B (same skill name,
    // different content), MCP app repo, handler repo, workflow.
    let skills_a = repo(&dir.join("skills-a"));
    write(
        &skills_a.join("skills/review/SKILL.md"),
        &skill_md("review", "review v1"),
    );
    write(
        &skills_a.join("workflows/daily.json"),
        r#"{"name":"daily","description":"daily flow"}"#,
    );
    commit(&skills_a, "v1");
    let skills_b = repo(&dir.join("skills-b"));
    write(
        &skills_b.join("skills/review/SKILL.md"),
        &skill_md("review", "review from B"),
    );
    commit(&skills_b, "b");
    let mcp_repo = repo(&dir.join("mcp-repo"));
    write(
        &mcp_repo.join("app/app.toml"),
        "id = \"dash\"\nname = \"Dash\"\ncommand = \"/bin/true\"\nargs = [\"--stdio\"]\n",
    );
    commit(&mcp_repo, "app");
    let handler_repo = repo(&dir.join("handler-repo"));
    write(
        &handler_repo.join("registry.toml"),
        "name = \"test\"\ndescription = \"test\"\n",
    );
    let hdir = handler_repo.join("handlers/com.example.text/shout");
    write(
        &hdir.join("handler.toml"),
        "version = \"1.0.0\"\nschema_version = 1\nlanguage = \"python\"\nentry = \"main.py\"\n\
         description = \"shout\"\neffect_class = \"pure\"\nmutating = false\n\
         input_schema = '''{\"type\":\"object\"}'''\n\
         output_schema = '''{\"type\":\"object\"}'''\n\n\
         [permissions]\nnetwork = false\nworkspace = \"none\"\nenv = []\n",
    );
    write(&hdir.join("main.py"), "print('{}')\n");
    write(&hdir.join("README.md"), "# shout\n");
    write(&hdir.join("test_input.json"), "{}\n");
    write(&hdir.join("test_output.json"), "{}\n");
    let handler_commit = commit(&handler_repo, "handler");

    let config = format!(
        "version: 1\nsources:\n  - kind: skill\n    url: {}\n  - kind: workflow\n    url: {}\n  - kind: mcp\n    url: {}\n  - kind: handler\n    url: {}\n",
        skills_a.display(),
        skills_a.display(),
        mcp_repo.display(),
        handler_repo.display()
    );
    // Preview: everything new, nothing applied.
    let (s, plan) = call(
        &app,
        "POST",
        "/api/v1/distribution/preview",
        &token,
        Some(json!({"config_text": config})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{plan}");
    assert_eq!(plan["counts"]["new"], 4, "{plan}");
    let (s, reg) = call(&app, "GET", "/api/v1/distribution", &token, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(reg["entries"].as_array().unwrap().len(), 0);

    // Apply without confirm: pending_review everywhere; MCP app
    // parked in its own registry too.
    let (s, applied) = call(
        &app,
        "POST",
        "/api/v1/distribution/apply",
        &token,
        Some(json!({"config_text": config})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{applied}");
    let (_, reg) = call(&app, "GET", "/api/v1/distribution", &token, None).await;
    assert!(
        entry(&reg, "skill", "review", "pending_review").is_some(),
        "{reg}"
    );
    assert!(entry(&reg, "workflow", "daily", "pending_review").is_some());
    assert!(entry(&reg, "mcp", "dash", "pending_review").is_some());
    let handler_name = reg["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "handler")
        .unwrap()["name"]
        .as_str()
        .unwrap()
        .to_string();
    let (_, apps) = call(&app, "GET", "/api/v1/mcp-apps", &token, None).await;
    assert_eq!(apps["items"][0]["status"], "pending_review", "{apps}");

    // Re-apply identical: dedupe (unchanged), no stacking.
    let (_, again) = call(
        &app,
        "POST",
        "/api/v1/distribution/apply",
        &token,
        Some(json!({"config_text": config})),
    )
    .await;
    assert_eq!(again["counts"]["unchanged"], 4, "{again}");
    let (_, reg) = call(&app, "GET", "/api/v1/distribution", &token, None).await;
    assert_eq!(reg["entries"].as_array().unwrap().len(), 4, "{reg}");

    // Confirm each kind: delegates activate (MCP active, handler
    // repo confirmed at pinned commit, skill/workflow materialised).
    for (kind, name) in [
        ("skill", "review"),
        ("workflow", "daily"),
        ("mcp", "dash"),
        ("handler", handler_name.as_str()),
    ] {
        let (s, out) = call(
            &app,
            "POST",
            "/api/v1/distribution/entries/action",
            &token,
            Some(json!({"kind": kind, "name": name, "action": "confirm"})),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{kind} {name}: {out}");
    }
    let (_, apps) = call(&app, "GET", "/api/v1/mcp-apps", &token, None).await;
    assert_eq!(apps["items"][0]["status"], "active", "{apps}");
    assert!(apps["items"][0]["commit"].as_str().is_some(), "{apps}");
    let (_, repos) = call(&app, "GET", "/api/v1/handler-repos", &token, None).await;
    let repo_row = repos["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["source"].as_str() == Some(handler_repo.to_string_lossy().as_ref()))
        .unwrap();
    assert_eq!(repo_row["status"], "active", "{repos}");
    assert_eq!(repo_row["current_commit"], handler_commit);
    assert!(dir.join("lake/skills/review/SKILL.md").is_file());
    assert!(dir.join("lake/workflows/daily.json").is_file());

    // Conflicting source B: preview conflict, apply parks it,
    // active entry untouched (no silent overwrite).
    let config_b = format!("skills:\n  - {}\n", skills_b.display());
    let (_, plan) = call(
        &app,
        "POST",
        "/api/v1/distribution/preview",
        &token,
        Some(json!({"config_text": config_b})),
    )
    .await;
    assert_eq!(plan["counts"]["conflict"], 1, "{plan}");
    let (_, applied) = call(
        &app,
        "POST",
        "/api/v1/distribution/apply",
        &token,
        Some(json!({"config_text": config_b, "confirm": true})),
    )
    .await;
    assert_eq!(applied["counts"]["conflict"], 1, "{applied}");
    let (_, reg) = call(&app, "GET", "/api/v1/distribution", &token, None).await;
    let active = entry(&reg, "skill", "review", "active").unwrap();
    assert_eq!(
        active["source_url"].as_str().unwrap(),
        skills_a.to_string_lossy()
    );
    assert!(
        entry(&reg, "skill", "review", "conflict").is_some(),
        "{reg}"
    );

    // Resolve rename: conflict becomes pending under new name.
    let (s, out) = call(
        &app,
        "POST",
        "/api/v1/distribution/entries/action",
        &token,
        Some(
            json!({"kind": "skill", "name": "review", "action": "rename",
                    "new_name": "review-b"}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{out}");
    let (_, reg) = call(&app, "GET", "/api/v1/distribution", &token, None).await;
    assert!(
        entry(&reg, "skill", "review-b", "pending_review").is_some(),
        "{reg}"
    );
    assert!(entry(&reg, "skill", "review", "conflict").is_none());

    // Changed + removed: edit A (review v2, drop nothing) then
    // sync skills; then delete skill file -> removed on sync.
    write(
        &skills_a.join("skills/review/SKILL.md"),
        &skill_md("review", "review v2"),
    );
    commit(&skills_a, "v2");
    let (_, synced) = call(
        &app,
        "POST",
        "/api/v1/distribution/sync",
        &token,
        Some(json!({"kind": "skill", "confirm": true})),
    )
    .await;
    // skills-a changed; skills-b source also recorded, its
    // `review` now conflicts again with the renamed entry? No:
    // review-b is a different name, so B's review conflicts with
    // A's active review once more.
    assert_eq!(synced["counts"]["changed"], 1, "{synced}");
    assert_eq!(synced["counts"]["conflict"], 1, "{synced}");
    // Resolve keep: discard B conflict.
    let (s, _) = call(
        &app,
        "POST",
        "/api/v1/distribution/entries/action",
        &token,
        Some(json!({"kind": "skill", "name": "review", "action": "keep"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let materialised = std::fs::read_to_string(dir.join("lake/skills/review/SKILL.md")).unwrap();
    assert!(materialised.contains("review v2"), "{materialised}");

    std::fs::remove_file(skills_a.join("skills/review/SKILL.md")).unwrap();
    write(
        &skills_a.join("skills/other/SKILL.md"),
        &skill_md("other", "other"),
    );
    commit(&skills_a, "v3");
    let config_a = format!("skills:\n  - {}\n", skills_a.display());
    let (_, plan) = call(
        &app,
        "POST",
        "/api/v1/distribution/preview",
        &token,
        Some(json!({"config_text": config_a})),
    )
    .await;
    assert_eq!(plan["counts"]["removed"], 1, "{plan}");
    assert_eq!(plan["counts"]["new"], 1, "{plan}");
    let (_, applied) = call(
        &app,
        "POST",
        "/api/v1/distribution/apply",
        &token,
        Some(json!({"config_text": config_a})),
    )
    .await;
    assert_eq!(applied["counts"]["removed"], 1, "{applied}");
    let (_, reg) = call(&app, "GET", "/api/v1/distribution", &token, None).await;
    assert!(entry(&reg, "skill", "review", "removed").is_some(), "{reg}");

    // Disable + remove MCP entry propagates to mcp-apps registry.
    let (s, _) = call(
        &app,
        "POST",
        "/api/v1/distribution/entries/action",
        &token,
        Some(json!({"kind": "mcp", "name": "dash", "action": "disable"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (_, apps) = call(&app, "GET", "/api/v1/mcp-apps", &token, None).await;
    assert_eq!(apps["items"][0]["status"], "disabled", "{apps}");
    let (s, _) = call(
        &app,
        "POST",
        "/api/v1/distribution/entries/action",
        &token,
        Some(json!({"kind": "mcp", "name": "dash", "action": "remove"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (_, apps) = call(&app, "GET", "/api/v1/mcp-apps", &token, None).await;
    assert_eq!(apps["items"].as_array().unwrap().len(), 0, "{apps}");
}
