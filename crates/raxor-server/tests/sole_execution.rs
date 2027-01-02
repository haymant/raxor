//! Sole-execution gaps: DSL publish revisions in place, slash
//! duplicates resolve to latest published revision, fresh-lake
//! local/`file://` handler-pack registration (handlers +
//! workflows + presets + app, pending -> confirm pin, sync),
//! configured handler repos auto-register, `publish=false`
//! never parks on approval, and slash runs bind the default
//! lake workspace / create the conversation.
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use raxor_server::{build_state, config::Config, router, AppState};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tower::ServiceExt;

async fn setup() -> (axum::Router, String, AppState, PathBuf) {
    let dir = std::env::temp_dir().join(format!("raxor-sole-{}", raxor_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = Config {
        database_url: format!("sqlite://{}?mode=rwc", dir.join("raxor.db").display()),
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
    };
    let state = build_state(cfg).await.unwrap();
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
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"))
        .header("idempotency-key", raxor_core::new_id());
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

/// A handler pack: handlers/ + workflows/ + presets/ + app/.
fn handler_pack(dir: &Path, version: &str) -> String {
    if !dir.join(".git").exists() {
        std::fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-b", "main"]);
    }
    write(
        &dir.join("handlers/com.example/publish/youtube/handler.toml"),
        &format!(
            "version = \"{version}\"\nschema_version = 1\nlanguage = \"python\"\n\
             entry = \"main.py\"\ndescription = \"publish\"\n\
             effect_class = \"external_non_idempotent\"\nmutating = true\n\
             timeout_ms = 600000\n\
             input_schema = '''{{\"type\":\"object\"}}'''\n\
             output_schema = '''{{\"type\":\"object\"}}'''\n\n\
             [permissions]\nnetwork = true\nworkspace = \"none\"\n\
             env = []\nsecret_env = []\n"
        ),
    );
    write(
        &dir.join("handlers/com.example/publish/youtube/main.py"),
        "import json,sys\n\
         env=json.load(sys.stdin)\n\
         print(json.dumps({\"published\": bool(env.get(\"input\",{}).get(\"publish\"))}))\n",
    );
    write(
        &dir.join("workflows/nip_video_maker.dsl"),
        "workflow nip_video_maker {\n  seq {\n    step m = handler builtin.map(set = {ok: true}) effects [pure];\n  }\n}\n",
    );
    write(
        &dir.join("presets/finance-daily.json"),
        r#"{"name":"finance-daily","description":"daily finance"}"#,
    );
    write(
        &dir.join("app/app.toml"),
        "id = \"pack-app\"\nname = \"Pack App\"\ncommand = \"/bin/true\"\nargs = [\"--stdio\"]\n",
    );
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-m", &format!("pack {version}")]);
    git(dir, &["rev-parse", "HEAD"])
}

async fn wait_run(app: &axum::Router, token: &str, run_id: &str) -> Value {
    for _ in 0..400 {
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
    panic!("run {run_id} never settled");
}

#[tokio::test]
async fn dsl_publish_revisions_same_name_and_slash_resolves_latest_duplicate() {
    let (app, token, state, _dir) = setup().await;
    let src = |greeting: &str| {
        format!(
            "workflow nip_video_maker {{\n  param prompt: string required;\n  seq {{\n    step m = handler builtin.map(set = {{greeting: \"{greeting}\"}}) effects [pure];\n  }}\n}}\n"
        )
    };
    let (s, first) = call(
        &app,
        "POST",
        "/api/v1/workflows/dsl/publish",
        &token,
        Some(json!({"source": src("v1")})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{first}");
    assert_eq!(first["reused_template"], json!(false));
    let (s, second) = call(
        &app,
        "POST",
        "/api/v1/workflows/dsl/publish",
        &token,
        Some(json!({"source": src("v2")})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{second}");
    assert_eq!(
        second["template_id"], first["template_id"],
        "republish = revision"
    );
    assert_eq!(second["reused_template"], json!(true));
    assert_eq!(second["revision"]["revision"], json!(2));

    // Legacy duplicates (JSON authoring can still create them):
    // slash resolves the latest published, never "ambiguous".
    let def = |greeting: &str| {
        json!({
            "schema_version": "raxor.workflow-template.v1",
            "params": [{"name": "prompt", "type": "string", "required": true}],
            "places": [{"key": "start", "is_start": true}, {"key": "done", "is_end": true}],
            "transitions": [{"key": "map", "handler_key": "builtin.map",
                "output_mappings": [{"to": "/greeting", "literal": greeting}]}],
            "arcs": [{"from": "start", "to": "map"}, {"from": "map", "to": "done"}]
        })
    };
    for greeting in ["dup-old", "dup-new"] {
        let (s, tpl) = call(
            &app,
            "POST",
            "/api/v1/workflow-templates",
            &token,
            Some(json!({"name": "Dup", "definition": def(greeting), "publish": true})),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{tpl}");
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    // No pre-created conversation, no workspace: slash creates /
    // binds both (default lake workspace).
    let conv_id = format!("conv-{}", raxor_core::new_id());
    let (s, body) = call(
        &app,
        "POST",
        "/ag-ui",
        &token,
        Some(json!({
            "threadId": conv_id, "runId": "run-sole-dup",
            "messages": [{"id": "m1", "role": "user",
                          "content": "/r[Dup] hello"}],
            "forwardedProps": {"conversationId": conv_id, "profileId": "default"},
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let raw = body["raw"].as_str().unwrap_or("");
    assert!(raw.contains("dup-new"), "{raw}");
    assert!(!raw.contains("is ambiguous"), "{raw}");
    assert!(raw.contains("RUN_FINISHED"), "{raw}");
    let convs = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT primary_workspace_id FROM conversations WHERE id = ?",
        &[json!(conv_id)],
    )
    .await
    .unwrap();
    let ws_id = convs[0]["primary_workspace_id"]
        .as_str()
        .unwrap()
        .to_string();
    let ws = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT root_path FROM workspaces WHERE id = ?",
        &[json!(ws_id)],
    )
    .await
    .unwrap();
    assert!(
        ws[0]["root_path"]
            .as_str()
            .unwrap()
            .ends_with("lake/workspace"),
        "{ws:?}"
    );
    let runs = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT workspace_id FROM workflow_runs WHERE conversation_id = ?",
        &[json!(conv_id)],
    )
    .await
    .unwrap();
    assert_eq!(runs[0]["workspace_id"], json!(ws_id));
}

#[tokio::test]
async fn fresh_lake_file_url_handler_pack_pending_confirm_sync() {
    let (app, token, state, dir) = setup().await;
    let pack = dir.join("pack");
    let commit1 = handler_pack(&pack, "1.0.0");
    let file_url = format!("file://{}", pack.display());

    // Setup via distribution API (same core as CLI/UI): pending.
    let (s, applied) = call(
        &app,
        "POST",
        "/api/v1/distribution/apply",
        &token,
        Some(json!({"kind": "handler", "url": file_url})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{applied}");
    let kinds: Vec<&str> = applied["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect();
    for kind in ["handler", "workflow", "preset", "mcp"] {
        assert!(kinds.contains(&kind), "pack discovers {kind}: {applied}");
    }
    assert!(
        applied["entries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["status"] == "pending_review" && e["commit"] == json!(commit1)),
        "{applied}"
    );
    // Nothing active in the handler registry yet.
    let repos = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT * FROM handler_repos WHERE source = ?",
        &[json!(pack.to_string_lossy())],
    )
    .await
    .unwrap();
    assert!(
        repos.is_empty(),
        "pending pack must not activate: {repos:?}"
    );

    // Confirm each entry: delegates pin commit + hash.
    let entries = applied["entries"].as_array().unwrap().clone();
    for e in &entries {
        let (s, out) = call(
            &app,
            "POST",
            "/api/v1/distribution/entries/action",
            &token,
            Some(json!({"kind": e["kind"], "name": e["name"], "action": "confirm"})),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{e}: {out}");
    }
    let repos = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT * FROM handler_repos WHERE source = ?",
        &[json!(pack.to_string_lossy())],
    )
    .await
    .unwrap();
    assert_eq!(repos.len(), 1, "{repos:?}");
    assert_eq!(repos[0]["status"], json!("active"));
    assert_eq!(repos[0]["current_commit"], json!(commit1));
    let handler_entries = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT * FROM handler_entries WHERE commit_sha = ?",
        &[json!(commit1)],
    )
    .await
    .unwrap();
    assert_eq!(handler_entries.len(), 1);
    assert_eq!(
        handler_entries[0]["source_hash"].as_str().unwrap().len(),
        64,
        "pinned source hash"
    );

    // DSL workflow from the pack published as a runnable template.
    let templates = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT t.name, r.status FROM workflow_templates t \
         JOIN workflow_template_revisions r ON r.workflow_template_id = t.id \
         WHERE t.name = 'nip_video_maker'",
        &[],
    )
    .await
    .unwrap();
    assert_eq!(templates.len(), 1, "{templates:?}");
    assert_eq!(templates[0]["status"], json!("published"));

    // Local change + sync (no network): changed, confirm pins new.
    let commit2 = handler_pack(&pack, "1.0.1");
    let (s, synced) = call(
        &app,
        "POST",
        "/api/v1/distribution/sync",
        &token,
        Some(json!({"confirm": true})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{synced}");
    let repos = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT * FROM handler_repos WHERE source = ?",
        &[json!(pack.to_string_lossy())],
    )
    .await
    .unwrap();
    assert_eq!(repos[0]["current_commit"], json!(commit2), "{repos:?}");
}

#[tokio::test]
async fn configured_handler_repos_auto_register_pending_then_confirm() {
    let (app, token, state, dir) = setup().await;
    let pack = dir.join("pack2");
    let commit1 = handler_pack(&pack, "2.0.0");
    let source = format!("file://{}", pack.display());

    // Explicit config only: without auto-confirm it parks pending.
    raxor_server::handler_registry::ensure_handler_repos(
        &state,
        std::slice::from_ref(&source),
        false,
    )
    .await
    .unwrap();
    let repos = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT * FROM handler_repos WHERE owner_id = 'system' AND source = ?",
        &[json!(pack.to_string_lossy())],
    )
    .await
    .unwrap();
    assert_eq!(repos.len(), 1, "{repos:?}");
    assert_eq!(repos[0]["status"], json!("pending_review"));
    assert_eq!(repos[0]["pending_commit"], json!(commit1));
    assert!(repos[0]["current_commit"].is_null());

    // RAXOR_AUTO_CONFIRM_HANDLERS=1 equivalent: confirm + pin.
    raxor_server::handler_registry::ensure_handler_repos(
        &state,
        std::slice::from_ref(&source),
        true,
    )
    .await
    .unwrap();
    let repos = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT * FROM handler_repos WHERE owner_id = 'system' AND source = ?",
        &[json!(pack.to_string_lossy())],
    )
    .await
    .unwrap();
    assert_eq!(repos[0]["status"], json!("active"), "{repos:?}");
    assert_eq!(repos[0]["current_commit"], json!(commit1));

    // publish=false never parks; publish=true gates (then deny).
    let (s, conv) = call(
        &app,
        "POST",
        "/api/v1/conversations",
        &token,
        Some(json!({"title": "publish gate"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{conv}");
    let conv_id = conv["id"].as_str().unwrap().to_string();
    let def = json!({
        "schema_version": "raxor.workflow-template.v1",
        "params": [{"name": "publish", "type": "boolean", "default": false}],
        "places": [{"key": "start", "is_start": true}, {"key": "done", "is_end": true}],
        "transitions": [{"key": "publish_youtube",
            "handler_key": "com.example.publish.youtube"}],
        "arcs": [{"from": "start", "to": "publish_youtube"},
                 {"from": "publish_youtube", "to": "done"}]
    });
    let (s, tpl) = call(
        &app,
        "POST",
        "/api/v1/workflow-templates",
        &token,
        Some(json!({"name": "publish-gate", "definition": def, "publish": true})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{tpl}");
    let tpl_id = tpl["id"].as_str().unwrap().to_string();

    let (s, run) = call(
        &app,
        "POST",
        "/api/v1/workflow-runs",
        &token,
        Some(json!({"conversation_id": conv_id, "template_id": tpl_id,
                    "params": {"publish": false}})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{run}");
    let run_id = run["workflow_run_id"]
        .as_str()
        .or_else(|| run["id"].as_str())
        .unwrap()
        .to_string();
    let done = wait_run(&app, &token, &run_id).await;
    assert_eq!(done["status"], json!("completed"), "{done}");
    let approvals = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT * FROM approvals WHERE workflow_run_id = ?",
        &[json!(run_id)],
    )
    .await
    .unwrap();
    assert!(
        approvals.is_empty(),
        "publish=false must not gate: {approvals:?}"
    );

    // publish=true still parks on approval; deny settles it.
    let (s, run) = call(
        &app,
        "POST",
        "/api/v1/workflow-runs",
        &token,
        Some(json!({"conversation_id": conv_id, "template_id": tpl_id,
                    "params": {"publish": true}})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{run}");
    let run_id = run["workflow_run_id"]
        .as_str()
        .or_else(|| run["id"].as_str())
        .unwrap()
        .to_string();
    let mut approval_id = String::new();
    for _ in 0..200 {
        let rows = raxor_server::db::fetch_all(
            &state.pool,
            "SELECT * FROM approvals WHERE workflow_run_id = ? AND status = 'pending'",
            &[json!(run_id)],
        )
        .await
        .unwrap();
        if let Some(row) = rows.first() {
            approval_id = row["id"].as_str().unwrap().to_string();
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(!approval_id.is_empty(), "publish=true must gate");
    let (s, _) = call(
        &app,
        "POST",
        &format!("/api/v1/approvals/{approval_id}/decision"),
        &token,
        Some(json!({"decision": "deny"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let done = wait_run(&app, &token, &run_id).await;
    assert_eq!(done["status"], json!("failed"), "{done}");
}
