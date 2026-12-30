//! Git handler registry + script handlers (docs/HANDLER-REGISTRY.md):
//! local registry init/idempotence/drafts, add->pending diff->
//! confirm->run for python/typescript/bash, sync diff + pinned old
//! source, mutating approval gate, failure classes, and the
//! local<->remote merge strategy (empty push, ff, diverged, dirty,
//! unrelated conflicts with local/remote/both resolutions).
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use raxor_server::{build_state, config::Config, router, AppState};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tower::ServiceExt;

fn cfg_for(dir: &Path) -> Config {
    Config {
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
        sandbox: Default::default(),
        serverless: false,
    }
}

async fn setup() -> (axum::Router, String, AppState, PathBuf) {
    let dir = std::env::temp_dir().join(format!("raxor-hr-{}", raxor_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let state = build_state(cfg_for(&dir)).await.unwrap();
    let token = std::fs::read_to_string(dir.join("lake/bootstrap-api-key.txt"))
        .unwrap()
        .trim()
        .to_string();
    (router(state.clone()), token, state, dir)
}

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    call_headers(app, method, uri, token, body, &[]).await
}

async fn call_headers(
    app: &axum::Router,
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
        "git {args:?} in {dir:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn handler_toml(language: &str, entry: &str, description: &str, extra: &str) -> String {
    format!(
        "version = \"1.0.0\"\nschema_version = 1\nlanguage = \"{language}\"\nentry = \"{entry}\"\n\
         description = \"{description}\"\neffect_class = \"pure\"\nmutating = false\n{extra}\n\
         input_schema = '''{{\"type\":\"object\"}}'''\n\
         output_schema = '''{{\"type\":\"object\"}}'''\n\n\
         [permissions]\nnetwork = false\nworkspace = \"none\"\nenv = []\n"
    )
}

fn add_handler(repo: &Path, rel: &str, toml: &str, entry: &str, source: &str) {
    write(&repo.join(rel).join("handler.toml"), toml);
    write(&repo.join(rel).join(entry), source);
    write(&repo.join(rel).join("README.md"), "# handler\n");
    write(&repo.join(rel).join("test_input.json"), "{}\n");
    write(&repo.join(rel).join("test_output.json"), "{}\n");
}

fn init_repo(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-b", "main"]);
    write(
        &dir.join("registry.toml"),
        "name = \"test\"\ndescription = \"test registry\"\n",
    );
    dir.to_path_buf()
}

fn commit_all(dir: &Path, message: &str) -> String {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-m", message]);
    git(dir, &["rev-parse", "HEAD"])
}

async fn conversation(app: &axum::Router, token: &str, workspace_id: Option<&str>) -> String {
    let mut body = json!({"title": "hr"});
    if let Some(ws) = workspace_id {
        body["primary_workspace_id"] = json!(ws);
    }
    let (s, conv) = call(app, "POST", "/api/v1/conversations", token, Some(body)).await;
    assert_eq!(s, StatusCode::CREATED, "{conv}");
    conv["id"].as_str().unwrap().to_string()
}

/// Single-transition template for `handler_key`, published.
async fn template_for(
    app: &axum::Router,
    token: &str,
    name: &str,
    handler_key: &str,
    args: Value,
) -> (StatusCode, Value) {
    let definition = json!({
        "schema_version": "raxor.workflow-template.v1",
        "params": [{"name": "text", "type": "string", "required": false, "default": "hello world"}],
        "places": [
            {"key": "start", "is_start": true},
            {"key": "done", "is_end": true}
        ],
        "transitions": [{
            "key": "step", "handler_key": handler_key, "handler_schema_version": 1,
            "args": args, "retry": {"max_attempts": 1}
        }],
        "arcs": [
            {"from": "start", "to": "step"},
            {"from": "step", "to": "done"}
        ]
    });
    call(
        app,
        "POST",
        "/api/v1/workflow-templates",
        token,
        Some(json!({"name": name, "definition": definition, "publish": true})),
    )
    .await
}

async fn run_template(
    app: &axum::Router,
    token: &str,
    conv: &str,
    template_id: &str,
    params: Value,
) -> Value {
    let key = raxor_core::new_id();
    let (s, run) = call_headers(
        app,
        "POST",
        "/api/v1/workflow-runs",
        token,
        Some(json!({
            "conversation_id": conv, "template_id": template_id, "params": params
        })),
        &[("idempotency-key", &key)],
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{run}");
    let run_id = run["id"].as_str().unwrap().to_string();
    wait_run(app, token, &run_id).await
}

async fn wait_run(app: &axum::Router, token: &str, run_id: &str) -> Value {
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
        if matches!(
            run["status"].as_str(),
            Some("completed" | "failed" | "cancelled")
        ) {
            return run;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("run {run_id} never finished");
}

fn end_payload(run: &Value) -> Value {
    run["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["place_key"] == "done" && t["state"] == "active")
        .unwrap_or_else(|| panic!("no done token in {run}"))["payload_json"]
        .clone()
}

fn error_classes(run: &Value) -> Vec<String> {
    run["transition_executions"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|e| e["error_class"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn local_registry_init_idempotent_draft_and_run() {
    let (app, token, _state, dir) = setup().await;
    let repo_dir = dir.join("lake/handlers-repo");
    assert!(repo_dir.join(".git").exists());
    assert!(repo_dir
        .join("handlers/com.example/text/word-count/main.py")
        .exists());
    let head = git(&repo_dir, &["rev-parse", "HEAD"]);

    let (s, repos) = call(&app, "GET", "/api/v1/handler-repos", &token, None).await;
    assert_eq!(s, StatusCode::OK, "{repos}");
    let local = repos["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "local")
        .expect("local repo registered")
        .clone();
    assert_eq!(local["status"], "active", "{local}");
    assert_eq!(local["current_commit"], head);
    assert_eq!(local["handler_count"], 3);
    assert_eq!(local["local"], true);

    let (s, handlers) = call(&app, "GET", "/api/v1/workflow-handlers", &token, None).await;
    assert_eq!(s, StatusCode::OK);
    let keys: Vec<&str> = handlers["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|h| h["handler_key"].as_str())
        .collect();
    assert!(keys.contains(&"builtin.latest_file"), "{keys:?}");
    assert!(keys.contains(&"com.example.text.word_count"), "{keys:?}");
    assert!(keys.contains(&"com.example.text.slugify"), "{keys:?}");
    assert!(keys.contains(&"com.example.text.line_count"), "{keys:?}");
    let word_count = handlers["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["handler_key"] == "com.example.text.word_count")
        .unwrap()
        .clone();
    assert_eq!(word_count["language"], "python");
    assert_eq!(word_count["repo_id"], "local");
    assert_eq!(word_count["commit_sha"], head);

    // Run the seeded python handler end to end (auto-pinned).
    let conv = conversation(&app, &token, None).await;
    let (s, template) =
        template_for(&app, &token, "wc", "com.example.text.word_count", json!({})).await;
    assert_eq!(s, StatusCode::CREATED, "{template}");
    let pin = &template["revision"]["definition_json"]["transitions"][0]["handler_pin"];
    assert_eq!(pin["registry_id"], "local", "{template}");
    assert_eq!(pin["commit_sha"], head);
    let run = run_template(
        &app,
        &token,
        &conv,
        template["id"].as_str().unwrap(),
        json!({"text": "one two three"}),
    )
    .await;
    assert_eq!(run["status"], "completed", "{run}");
    let payload = end_payload(&run);
    assert_eq!(payload["words"], 3, "{payload}");
    assert_eq!(payload["_script_handler"]["language"], "python");
    assert_eq!(payload["_script_handler"]["commit_sha"], head);

    // Draft defaults to the local registry, lands in a worktree on
    // a draft branch, no commit/push, main tree untouched.
    let (s, draft) = call(
        &app,
        "POST",
        "/api/v1/handler-repos/drafts",
        &token,
        Some(json!({
            "namespace": "com.example.text", "name": "shout", "language": "python",
            "description": "Uppercase text",
            "source": "import json,sys\ne=json.load(sys.stdin)\nprint(json.dumps({\"text\": e[\"input\"].get(\"text\",\"\").upper()}))\n",
            "effect_class": "pure", "mutating": false,
            "permissions": {"network": false, "workspace": "none", "env": []},
            "input_schema": {"type": "object"},
            "output_schema": {"type": "object"},
            "tags": ["text"]
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{draft}");
    assert_eq!(draft["repo_id"], "local");
    assert_eq!(draft["handler_key"], "com.example.text.shout");
    assert_eq!(draft["pushed"], false);
    let worktree = PathBuf::from(draft["worktree_path"].as_str().unwrap());
    assert!(worktree
        .join("handlers/com.example.text/shout/handler.toml")
        .exists());
    assert!(worktree
        .join("handlers/com.example.text/shout/main.py")
        .exists());
    assert!(draft["git_status"]
        .as_str()
        .unwrap()
        .contains("handlers/com.example.text/"));
    assert!(!repo_dir.join("handlers/com.example.text/shout").exists());
    let branches = git(&repo_dir, &["branch", "--list"]);
    assert!(
        branches.contains(draft["branch"].as_str().unwrap()),
        "{branches}"
    );

    // Duplicate draft of a current handler is rejected.
    let (s, dup) = call(
        &app,
        "POST",
        "/api/v1/handler-repos/local/drafts",
        &token,
        Some(json!({
            "namespace": "com.example.text", "name": "word-count", "language": "python",
            "source": "print('{}')\n"
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{dup}");

    // Second start: same commit, no duplicate row, examples not
    // reseeded over the existing repo.
    let state2 = build_state(cfg_for(&dir)).await.unwrap();
    let app2 = router(state2);
    let (s, repos) = call(&app2, "GET", "/api/v1/handler-repos", &token, None).await;
    assert_eq!(s, StatusCode::OK);
    let locals: Vec<&Value> = repos["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["id"] == "local")
        .collect();
    assert_eq!(locals.len(), 1, "{repos}");
    assert_eq!(locals[0]["current_commit"], head);
    assert_eq!(git(&repo_dir, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&repo_dir, &["rev-list", "--count", "HEAD"]), "1");
}

#[tokio::test]
async fn registry_flow_three_languages_sync_pin_archive() {
    let (app, token, _state, dir) = setup().await;
    let src = init_repo(&dir.join("src-repo"));
    add_handler(
        &src,
        "handlers/acme/echo/py-echo",
        &handler_toml("python", "main.py", "Echo marker py", ""),
        "main.py",
        "import json,sys\ne=json.load(sys.stdin)\nprint(json.dumps({\"text\": e[\"input\"].get(\"text\",\"\"), \"marker\": \"py-v1\"}))\n",
    );
    add_handler(
        &src,
        "handlers/acme/echo/ts-echo",
        &handler_toml("typescript", "main.ts", "Echo marker ts", ""),
        "main.ts",
        "import { readFileSync } from \"node:fs\";\nconst e = JSON.parse(readFileSync(0, \"utf8\")) as { input: { text?: string } };\nconst marker: string = \"ts-v1\";\nconsole.log(JSON.stringify({ text: e.input?.text ?? \"\", marker }));\n",
    );
    add_handler(
        &src,
        "handlers/acme/echo/sh-echo",
        &handler_toml("bash", "main.sh", "Echo marker sh", ""),
        "main.sh",
        "#!/usr/bin/env bash\ncat >/dev/null\nprintf '{\"marker\": \"sh-v1\"}\\n'\n",
    );
    let commit1 = commit_all(&src, "handlers v1");

    // Add: pending review, diff shows 3 added, nothing current yet.
    let (s, repo) = call(
        &app,
        "POST",
        "/api/v1/handler-repos",
        &token,
        Some(json!({"name": "acme", "source": src.to_string_lossy()})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{repo}");
    assert_eq!(repo["status"], "pending_review", "{repo}");
    assert_eq!(repo["pending_commit"], commit1);
    assert_eq!(repo["pending_diff"]["added"].as_array().unwrap().len(), 3);
    assert_eq!(repo["handler_count"], 0);
    let repo_id = repo["id"].as_str().unwrap().to_string();
    let (s, handlers) = call(
        &app,
        "GET",
        &format!("/api/v1/handler-repos/{repo_id}/handlers"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(handlers["items"].as_array().unwrap().len(), 0);

    // Confirm with wrong commit is rejected; correct activates.
    let (s, bad) = call(
        &app,
        "POST",
        &format!("/api/v1/handler-repos/{repo_id}/confirm"),
        &token,
        Some(json!({"commit_sha": "deadbeef"})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{bad}");
    let (s, repo) = call(
        &app,
        "POST",
        &format!("/api/v1/handler-repos/{repo_id}/confirm"),
        &token,
        Some(json!({"commit_sha": commit1})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{repo}");
    assert_eq!(repo["status"], "active");
    assert_eq!(repo["current_commit"], commit1);
    assert_eq!(repo["handler_count"], 3);

    // List/search/namespace/detail.
    let (s, handlers) = call(
        &app,
        "GET",
        &format!("/api/v1/handler-repos/{repo_id}/handlers?search=marker%20ts"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(handlers["items"].as_array().unwrap().len(), 1, "{handlers}");
    let (s, handlers) = call(
        &app,
        "GET",
        &format!("/api/v1/handler-repos/{repo_id}/handlers?namespace=acme.echo"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(handlers["items"].as_array().unwrap().len(), 3);
    let (s, detail) = call(
        &app,
        "GET",
        &format!("/api/v1/handler-repos/{repo_id}/handlers/acme.echo.py_echo"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{detail}");
    assert!(detail["source"].as_str().unwrap().contains("py-v1"));
    assert_eq!(detail["handler_pin"]["registry_id"], repo_id);

    // Run each language.
    let conv = conversation(&app, &token, None).await;
    let mut template_ids = Vec::new();
    for (key, marker, language) in [
        ("acme.echo.py_echo", "py-v1", "python"),
        ("acme.echo.ts_echo", "ts-v1", "typescript"),
        ("acme.echo.sh_echo", "sh-v1", "bash"),
    ] {
        let (s, template) = template_for(&app, &token, key, key, json!({})).await;
        assert_eq!(s, StatusCode::CREATED, "{template}");
        let template_id = template["id"].as_str().unwrap().to_string();
        let run = run_template(&app, &token, &conv, &template_id, json!({})).await;
        assert_eq!(run["status"], "completed", "{key}: {run}");
        let payload = end_payload(&run);
        assert_eq!(payload["marker"], marker, "{payload}");
        assert_eq!(payload["_script_handler"]["language"], language);
        assert_eq!(payload["_script_handler"]["commit_sha"], commit1);
        template_ids.push(template_id);
    }

    // Explicit stale pin rejected at save.
    let mut definition = json!({
        "schema_version": "raxor.workflow-template.v1",
        "params": [],
        "places": [{"key": "start", "is_start": true}, {"key": "done", "is_end": true}],
        "transitions": [{
            "key": "step", "handler_key": "acme.echo.py_echo",
            "handler_pin": {"registry_id": repo_id, "version": "1.0.0",
                            "commit_sha": "0000000000000000000000000000000000000000",
                            "source_hash": "deadbeef"},
            "args": {}, "retry": {"max_attempts": 1}
        }],
        "arcs": [{"from": "start", "to": "step"}, {"from": "step", "to": "done"}]
    });
    let (s, rejected) = call(
        &app,
        "POST",
        "/api/v1/workflow-templates",
        &token,
        Some(json!({"name": "stale", "definition": definition.clone(), "publish": true})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{rejected}");
    definition["transitions"][0]
        .as_object_mut()
        .unwrap()
        .remove("handler_pin");

    // Sync a changed handler: diff pending, current unchanged,
    // old pinned template still runs v1 before and after confirm.
    write(
        &src.join("handlers/acme/echo/py-echo/main.py"),
        "import json,sys\ne=json.load(sys.stdin)\nprint(json.dumps({\"text\": e[\"input\"].get(\"text\",\"\"), \"marker\": \"py-v2\"}))\n",
    );
    let commit2 = commit_all(&src, "py v2");
    let (s, repo) = call(
        &app,
        "POST",
        &format!("/api/v1/handler-repos/{repo_id}/sync"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{repo}");
    assert_eq!(repo["status"], "pending_review");
    assert_eq!(repo["current_commit"], commit1);
    assert_eq!(repo["pending_commit"], commit2);
    assert_eq!(repo["pending_diff"]["changed"].as_array().unwrap().len(), 1);
    assert_eq!(repo["pending_diff"]["unchanged_count"], 2);
    let run = run_template(&app, &token, &conv, &template_ids[0], json!({})).await;
    assert_eq!(end_payload(&run)["marker"], "py-v1");

    let (s, repo) = call(
        &app,
        "POST",
        &format!("/api/v1/handler-repos/{repo_id}/confirm"),
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{repo}");
    assert_eq!(repo["current_commit"], commit2);
    // Old template still pinned to v1 source.
    let run = run_template(&app, &token, &conv, &template_ids[0], json!({})).await;
    assert_eq!(end_payload(&run)["marker"], "py-v1", "{run}");
    // New template auto-pins v2.
    let (s, template) = template_for(&app, &token, "py-v2", "acme.echo.py_echo", json!({})).await;
    assert_eq!(s, StatusCode::CREATED, "{template}");
    let run = run_template(
        &app,
        &token,
        &conv,
        template["id"].as_str().unwrap(),
        json!({}),
    )
    .await;
    assert_eq!(end_payload(&run)["marker"], "py-v2");

    // Archive: leaves current registry, new templates rejected,
    // pinned execution still runs from stored snapshot.
    let (s, repo) = call(
        &app,
        "DELETE",
        &format!("/api/v1/handler-repos/{repo_id}"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{repo}");
    assert_eq!(repo["status"], "archived");
    assert_eq!(repo["handler_count"], 0);
    let (s, rejected) = template_for(
        &app,
        &token,
        "after-archive",
        "acme.echo.py_echo",
        json!({}),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{rejected}");
    let run = run_template(&app, &token, &conv, &template_ids[0], json!({})).await;
    assert_eq!(run["status"], "completed", "{run}");
    assert_eq!(end_payload(&run)["marker"], "py-v1");
}

#[tokio::test]
async fn mutating_approval_gate_approve_and_deny() {
    let (app, token, state, dir) = setup().await;
    let src = init_repo(&dir.join("src-repo"));
    let mut toml = handler_toml("python", "main.py", "Write a marker file", "");
    toml = toml
        .replace("mutating = false", "mutating = true")
        .replace(
            "effect_class = \"pure\"",
            "effect_class = \"local_idempotent\"",
        )
        .replace("workspace = \"none\"", "workspace = \"write\"");
    add_handler(
        &src,
        "handlers/acme/files/write-marker",
        &toml,
        "main.py",
        "import json,sys\njson.load(sys.stdin)\nopen('marker.txt','a').write('x')\nprint(json.dumps({\"written\": True}))\n",
    );
    commit_all(&src, "mutating handler");
    let (s, repo) = call(
        &app,
        "POST",
        "/api/v1/handler-repos",
        &token,
        Some(json!({"source": src.to_string_lossy()})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{repo}");
    let repo_id = repo["id"].as_str().unwrap().to_string();
    let (s, _) = call(
        &app,
        "POST",
        &format!("/api/v1/handler-repos/{repo_id}/confirm"),
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);

    let ws_root = dir.join("ws");
    std::fs::create_dir_all(&ws_root).unwrap();
    let (s, ws) = call(
        &app,
        "POST",
        "/api/v1/workspaces",
        &token,
        Some(json!({"name": "ws", "root_path": ws_root.to_string_lossy()})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{ws}");
    let conv = conversation(&app, &token, Some(ws["id"].as_str().unwrap())).await;
    let (s, template) = template_for(
        &app,
        &token,
        "write-marker",
        "acme.files.write_marker",
        json!({}),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{template}");
    let template_id = template["id"].as_str().unwrap().to_string();

    async fn start_run(app: &axum::Router, token: &str, conv: &str, template_id: &str) -> String {
        let key = raxor_core::new_id();
        let (s, run) = call_headers(
            app,
            "POST",
            "/api/v1/workflow-runs",
            token,
            Some(json!({"conversation_id": conv, "template_id": template_id, "params": {}})),
            &[("idempotency-key", &key)],
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{run}");
        run["id"].as_str().unwrap().to_string()
    }
    async fn pending_approval(state: &AppState, run_id: &str) -> String {
        for _ in 0..200 {
            let rows = raxor_server::db::fetch_all(
                &state.pool,
                "SELECT * FROM approvals WHERE workflow_run_id = ? AND status = 'pending'",
                &[json!(run_id)],
            )
            .await
            .unwrap();
            if let Some(row) = rows.first() {
                assert_eq!(row["capability"], "script_handler");
                return row["id"].as_str().unwrap().to_string();
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        panic!("no pending approval for run {run_id}");
    }

    // Approve: gate resumes the same attempt, file written once.
    let run_id = start_run(&app, &token, &conv, &template_id).await;
    let approval_id = pending_approval(&state, &run_id).await;
    assert!(!ws_root.join("marker.txt").exists());
    let (s, decided) = call(
        &app,
        "POST",
        &format!("/api/v1/approvals/{approval_id}/decision"),
        &token,
        Some(json!({"decision": "allow_once"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{decided}");
    let run = wait_run(&app, &token, &run_id).await;
    assert_eq!(run["status"], "completed", "{run}");
    assert_eq!(
        std::fs::read_to_string(ws_root.join("marker.txt")).unwrap(),
        "x"
    );
    assert_eq!(
        end_payload(&run)["_script_handler"]["approval_id"],
        approval_id
    );

    // Deny: approval_denied failure, no second write.
    let run_id = start_run(&app, &token, &conv, &template_id).await;
    let approval_id = pending_approval(&state, &run_id).await;
    let (s, _) = call(
        &app,
        "POST",
        &format!("/api/v1/approvals/{approval_id}/decision"),
        &token,
        Some(json!({"decision": "deny"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let run = wait_run(&app, &token, &run_id).await;
    assert_eq!(run["status"], "failed", "{run}");
    assert!(
        error_classes(&run).contains(&"approval_denied".to_string()),
        "{run}"
    );
    assert_eq!(
        std::fs::read_to_string(ws_root.join("marker.txt")).unwrap(),
        "x"
    );
}

#[tokio::test]
async fn script_failure_classes_and_invalid_spec() {
    let (app, token, _state, dir) = setup().await;
    let src = init_repo(&dir.join("src-repo"));
    add_handler(
        &src,
        "handlers/acme/fail/slow",
        &handler_toml("python", "main.py", "Sleep", "timeout_ms = 300"),
        "main.py",
        "import time,json\ntime.sleep(5)\nprint(json.dumps({\"ok\": True}))\n",
    );
    add_handler(
        &src,
        "handlers/acme/fail/loud",
        &handler_toml("python", "main.py", "Loud", "max_output_bytes = 1024"),
        "main.py",
        "print('x' * 100000)\n",
    );
    let mut needs_toml = handler_toml("python", "main.py", "Needs field", "");
    needs_toml = needs_toml.replace(
        "input_schema = '''{\"type\":\"object\"}'''",
        "input_schema = '''{\"type\":\"object\",\"required\":[\"needed\"]}'''",
    );
    add_handler(
        &src,
        "handlers/acme/fail/needs-field",
        &needs_toml,
        "main.py",
        "import json\nprint(json.dumps({\"ok\": True}))\n",
    );
    let mut bad_out_toml = handler_toml("python", "main.py", "Bad output", "");
    bad_out_toml = bad_out_toml.replace(
        "output_schema = '''{\"type\":\"object\"}'''",
        "output_schema = '''{\"type\":\"object\",\"required\":[\"needed\"]}'''",
    );
    add_handler(
        &src,
        "handlers/acme/fail/bad-output",
        &bad_out_toml,
        "main.py",
        "import json\nprint(json.dumps({\"other\": 1}))\n",
    );
    commit_all(&src, "failure handlers");
    let (s, repo) = call(
        &app,
        "POST",
        "/api/v1/handler-repos",
        &token,
        Some(json!({"source": src.to_string_lossy()})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{repo}");
    let repo_id = repo["id"].as_str().unwrap().to_string();
    let (s, _) = call(
        &app,
        "POST",
        &format!("/api/v1/handler-repos/{repo_id}/confirm"),
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let conv = conversation(&app, &token, None).await;
    for (key, class) in [
        ("acme.fail.slow", "script_timeout"),
        ("acme.fail.loud", "output_too_large"),
        ("acme.fail.needs_field", "validation"),
        ("acme.fail.bad_output", "script_output_invalid"),
    ] {
        let (s, template) = template_for(&app, &token, key, key, json!({})).await;
        assert_eq!(s, StatusCode::CREATED, "{template}");
        let run = run_template(
            &app,
            &token,
            &conv,
            template["id"].as_str().unwrap(),
            json!({}),
        )
        .await;
        assert_eq!(run["status"], "failed", "{key}: {run}");
        assert!(
            error_classes(&run).contains(&class.to_string()),
            "{key} want {class}: {run}"
        );
    }

    // Invalid spec: visible error status, no activation.
    let bad = init_repo(&dir.join("bad-repo"));
    add_handler(
        &bad,
        "handlers/acme/bad/broken",
        &handler_toml("python", "main.ts", "Entry mismatch", ""),
        "main.ts",
        "console.log('{}')\n",
    );
    commit_all(&bad, "broken");
    let (s, repo) = call(
        &app,
        "POST",
        "/api/v1/handler-repos",
        &token,
        Some(json!({"source": bad.to_string_lossy()})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{repo}");
    assert_eq!(repo["status"], "error", "{repo}");
    assert!(
        repo["last_error"].as_str().unwrap().contains("entry"),
        "{repo}"
    );
    assert_eq!(repo["handler_count"], 0);
    let bad_id = repo["id"].as_str().unwrap().to_string();
    let (s, rejected) = call(
        &app,
        "POST",
        &format!("/api/v1/handler-repos/{bad_id}/confirm"),
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{rejected}");
    // Discard of a never-confirmed repo archives it.
    let (s, repo) = call(
        &app,
        "POST",
        &format!("/api/v1/handler-repos/{bad_id}/discard-pending"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{repo}");
    assert_eq!(repo["status"], "archived");
}

fn bare_remote(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "--bare", "-b", "main", "."]);
    dir.to_path_buf()
}

fn clone_other(bare: &Path, dir: &Path) -> PathBuf {
    let out = std::process::Command::new("git")
        .args(["clone", &bare.to_string_lossy(), &dir.to_string_lossy()])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    git(dir, &["config", "user.name", "test"]);
    git(dir, &["config", "user.email", "test@localhost"]);
    dir.to_path_buf()
}

#[tokio::test]
async fn local_remote_push_ff_diverged_dirty() {
    let (app, token, _state, dir) = setup().await;
    let bare = bare_remote(&dir.join("bare.git"));
    let local_dir = dir.join("lake/handlers-repo");

    // Configure remote: set + fetch, empty remote reported.
    let (s, repo) = call(
        &app,
        "POST",
        "/api/v1/handler-repos/local/remote",
        &token,
        Some(json!({"url": bare.to_string_lossy()})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{repo}");
    assert_eq!(repo["remote_url"], bare.to_string_lossy().as_ref());
    assert_eq!(repo["remote_empty"], true, "{repo}");
    assert_eq!(repo["dirty"], false);
    assert_eq!(repo["conflict"], false);

    // Push requires explicit confirm; then empty remote gets main.
    let (s, rejected) = call(
        &app,
        "POST",
        "/api/v1/handler-repos/local/push",
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{rejected}");
    let (s, pushed) = call(
        &app,
        "POST",
        "/api/v1/handler-repos/local/push",
        &token,
        Some(json!({"confirm": true})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{pushed}");
    assert_eq!(pushed["pushed"], true);
    assert_eq!(pushed["repo"]["ahead"], 0);
    assert_eq!(pushed["repo"]["behind"], 0);
    assert_eq!(pushed["repo"]["remote_empty"], false);
    assert_eq!(
        git(&bare, &["rev-parse", "refs/heads/main"]),
        git(&local_dir, &["rev-parse", "HEAD"])
    );

    // Behind: other clone adds a handler; merge fast-forwards and
    // activates it.
    let other = clone_other(&bare, &dir.join("other"));
    add_handler(
        &other,
        "handlers/acme/text/upper",
        &handler_toml("python", "main.py", "Uppercase", ""),
        "main.py",
        "import json,sys\ne=json.load(sys.stdin)\nprint(json.dumps({\"text\": e[\"input\"].get(\"text\",\"\").upper()}))\n",
    );
    commit_all(&other, "add upper");
    git(&other, &["push", "origin", "main"]);
    let (s, merged) = call(
        &app,
        "POST",
        "/api/v1/handler-repos/local/merge",
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{merged}");
    assert_eq!(merged["kind"], "fast_forward");
    assert_eq!(merged["activated"], true);
    assert_eq!(merged["diff"]["added"].as_array().unwrap().len(), 1);
    let (s, handlers) = call(
        &app,
        "GET",
        "/api/v1/handler-repos/local/handlers?search=upper",
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(handlers["items"].as_array().unwrap().len(), 1, "{handlers}");

    // Diverged non-conflict: remote adds one handler, local commits
    // another via the commit endpoint; merge combines both.
    git(&other, &["pull", "origin", "main"]);
    add_handler(
        &other,
        "handlers/acme/text/lower",
        &handler_toml("python", "main.py", "Lowercase", ""),
        "main.py",
        "import json,sys\ne=json.load(sys.stdin)\nprint(json.dumps({\"text\": e[\"input\"].get(\"text\",\"\").lower()}))\n",
    );
    commit_all(&other, "add lower");
    git(&other, &["push", "origin", "main"]);

    add_handler(
        &local_dir,
        "handlers/acme/text/reverse",
        &handler_toml("python", "main.py", "Reverse", ""),
        "main.py",
        "import json,sys\ne=json.load(sys.stdin)\nprint(json.dumps({\"text\": e[\"input\"].get(\"text\",\"\")[::-1]}))\n",
    );
    // Dirty blocks merge and push.
    let (s, rejected) = call(
        &app,
        "POST",
        "/api/v1/handler-repos/local/merge",
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{rejected}");
    assert!(rejected["error"].as_str().unwrap().contains("dirty"));
    let (s, rejected) = call(
        &app,
        "POST",
        "/api/v1/handler-repos/local/push",
        &token,
        Some(json!({"confirm": true})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{rejected}");
    // Commit endpoint commits + activates local handler.
    let (s, committed) = call(
        &app,
        "POST",
        "/api/v1/handler-repos/local/commit",
        &token,
        Some(json!({"message": "add reverse"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{committed}");
    assert_eq!(committed["activated"], true);
    assert_eq!(committed["repo"]["dirty"], false);

    let (s, merged) = call(
        &app,
        "POST",
        "/api/v1/handler-repos/local/merge",
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{merged}");
    assert_eq!(merged["kind"], "merge");
    assert_eq!(merged["activated"], true);
    let (s, handlers) = call(
        &app,
        "GET",
        "/api/v1/handler-repos/local/handlers?namespace=acme.text",
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(handlers["items"].as_array().unwrap().len(), 3, "{handlers}");
    // Push the merge explicitly.
    let (s, pushed) = call(
        &app,
        "POST",
        "/api/v1/handler-repos/local/push",
        &token,
        Some(json!({"confirm": true})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{pushed}");
    assert_eq!(pushed["repo"]["ahead"], 0);
    assert_eq!(pushed["repo"]["behind"], 0);
}

/// Fresh local registry + unrelated remote carrying a conflicting
/// word-count handler (different version/content) and a unique one.
async fn unrelated_setup() -> (axum::Router, String, PathBuf, PathBuf) {
    let (app, token, _state, dir) = setup().await;
    let remote_src = init_repo(&dir.join("unrelated-src"));
    let mut toml = handler_toml("python", "main.py", "Count words remotely", "");
    toml = toml.replace("version = \"1.0.0\"", "version = \"2.0.0\"");
    add_handler(
        &remote_src,
        "handlers/com.example/text/word-count",
        &toml,
        "main.py",
        "import json,sys\ne=json.load(sys.stdin)\nprint(json.dumps({\"words\": 999, \"remote\": True}))\n",
    );
    add_handler(
        &remote_src,
        "handlers/acme/text/remote-only",
        &handler_toml("python", "main.py", "Remote only", ""),
        "main.py",
        "import json\nprint(json.dumps({\"remote_only\": True}))\n",
    );
    commit_all(&remote_src, "unrelated handlers");
    let bare = bare_remote(&dir.join("unrelated.git"));
    git(&remote_src, &["push", &bare.to_string_lossy(), "main"]);
    let (s, repo) = call(
        &app,
        "POST",
        "/api/v1/handler-repos/local/remote",
        &token,
        Some(json!({"url": bare.to_string_lossy()})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{repo}");
    assert_eq!(repo["unrelated"], true, "{repo}");
    (app, token, dir, bare)
}

#[tokio::test]
async fn unrelated_conflict_resolutions() {
    // both: local stays, remote lands as word-count-remote.
    let (app, token, _dir, _bare) = unrelated_setup().await;
    let (s, conflict) = call(
        &app,
        "POST",
        "/api/v1/handler-repos/local/merge",
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(conflict["status"], "conflict");
    assert_eq!(conflict["unrelated"], true);
    let conflicts = conflict["conflicts"].as_array().unwrap().clone();
    let wc = conflicts
        .iter()
        .find(|c| c["path"] == "handlers/com.example/text/word-count")
        .unwrap_or_else(|| panic!("word-count conflict missing: {conflict}"))
        .clone();
    assert_eq!(wc["handler_key"], "com.example.text.word_count");
    assert_eq!(wc["local"]["version"], "1.0.0");
    assert_eq!(wc["remote"]["version"], "2.0.0");
    assert_ne!(wc["local"]["hash"], wc["remote"]["hash"]);
    // Incomplete resolutions keep the conflict state.
    let (s, still) = call(
        &app,
        "POST",
        "/api/v1/handler-repos/local/merge/resolve",
        &token,
        Some(json!({"resolutions": {}})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{still}");
    assert!(!still["missing_resolutions"].as_array().unwrap().is_empty());
    // Resolve everything: handler=both, other files=local.
    let mut resolutions = serde_json::Map::new();
    for c in &conflicts {
        let path = c["path"].as_str().unwrap();
        resolutions.insert(
            path.to_string(),
            json!(if c["handler_key"].is_null() {
                "local"
            } else {
                "both"
            }),
        );
    }
    let (s, merged) = call(
        &app,
        "POST",
        "/api/v1/handler-repos/local/merge/resolve",
        &token,
        Some(json!({"resolutions": resolutions})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{merged}");
    assert_eq!(merged["activated"], true);
    let (s, handlers) = call(
        &app,
        "GET",
        "/api/v1/handler-repos/local/handlers?search=word",
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let keys: Vec<&str> = handlers["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|h| h["handler_key"].as_str())
        .collect();
    assert!(keys.contains(&"com.example.text.word_count"), "{keys:?}");
    assert!(
        keys.contains(&"com.example.text.word_count_remote"),
        "{keys:?}"
    );
    let (s, handlers) = call(
        &app,
        "GET",
        "/api/v1/handler-repos/local/handlers?search=remote-only",
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(handlers["items"].as_array().unwrap().len(), 1);

    // local: remote word-count discarded, unique handler kept.
    let (app, token, _dir, _bare) = unrelated_setup().await;
    let (s, conflict) = call(
        &app,
        "POST",
        "/api/v1/handler-repos/local/merge",
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{conflict}");
    let mut resolutions = serde_json::Map::new();
    for c in conflict["conflicts"].as_array().unwrap() {
        resolutions.insert(c["path"].as_str().unwrap().to_string(), json!("local"));
    }
    let (s, merged) = call(
        &app,
        "POST",
        "/api/v1/handler-repos/local/merge/resolve",
        &token,
        Some(json!({"resolutions": resolutions})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{merged}");
    let (s, detail) = call(
        &app,
        "GET",
        "/api/v1/handler-repos/local/handlers/com.example.text.word_count",
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{detail}");
    assert_eq!(detail["version"], "1.0.0");

    // remote: remote word-count wins; abort path also exercised on
    // a fourth setup before resolving.
    let (app, token, _dir, _bare) = unrelated_setup().await;
    let (s, conflict) = call(
        &app,
        "POST",
        "/api/v1/handler-repos/local/merge",
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{conflict}");
    let (s, aborted) = call(
        &app,
        "POST",
        "/api/v1/handler-repos/local/merge/abort",
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{aborted}");
    assert_eq!(aborted["repo"]["conflict"], false);
    assert_eq!(aborted["repo"]["dirty"], false);
    // Merge again and resolve remote.
    let (s, conflict) = call(
        &app,
        "POST",
        "/api/v1/handler-repos/local/merge",
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{conflict}");
    let mut resolutions = serde_json::Map::new();
    for c in conflict["conflicts"].as_array().unwrap() {
        resolutions.insert(c["path"].as_str().unwrap().to_string(), json!("remote"));
    }
    let (s, merged) = call(
        &app,
        "POST",
        "/api/v1/handler-repos/local/merge/resolve",
        &token,
        Some(json!({"resolutions": resolutions})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{merged}");
    let (s, detail) = call(
        &app,
        "GET",
        "/api/v1/handler-repos/local/handlers/com.example.text.word_count",
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{detail}");
    assert_eq!(detail["version"], "2.0.0");
}

#[tokio::test]
async fn export_import_script_template() {
    let (app, token, _state, _dir) = setup().await;
    let (s, template) = template_for(
        &app,
        &token,
        "wc-export",
        "com.example.text.word_count",
        json!({}),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{template}");
    let template_id = template["id"].as_str().unwrap().to_string();
    let (s, export) = call(
        &app,
        "GET",
        &format!("/api/v1/workflow-templates/{template_id}/export"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{export}");
    assert_eq!(
        export["revision"]["definition"]["transitions"][0]["handler_pin"]["registry_id"],
        "local"
    );
    let (s, imported) = call(
        &app,
        "POST",
        "/api/v1/workflow-templates/import",
        &token,
        Some(json!({"export": export})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{imported}");
    let conv = conversation(&app, &token, None).await;
    let run = run_template(
        &app,
        &token,
        &conv,
        imported["id"].as_str().unwrap(),
        json!({"text": "a b c d"}),
    )
    .await;
    assert_eq!(run["status"], "completed", "{run}");
    assert_eq!(end_payload(&run)["words"], 4);
}
