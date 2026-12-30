//! Wave B dry-run sandbox acceptance: deterministic template
//! dry-run in an isolated git-worktree snapshot (write handler
//! executes in the sandbox, original workspace untouched, diff
//! captured), dirty-workspace inclusion, external/non-idempotent
//! and agent_task mocking with recorded outputs, no-workspace
//! failure, pinned-input reproducibility, proposal dry-run with
//! source-chat recorded outputs, and the readonly agent_task
//! policy (direct LLM read-only tools only; ACP mocked).
use axum::{
    body::Body,
    extract::State,
    http::{Request, StatusCode},
    response::Response,
    routing::post,
    Json, Router,
};
use raxor_server::{build_state, config::Config, router, AppState};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

async fn setup() -> (Router, String, AppState, PathBuf) {
    let dir = std::env::temp_dir().join(format!("raxor-dry-{}", raxor_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = Config {
        database_url: format!("sqlite://{}/db.sqlite", dir.display()),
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
    };
    let state = build_state(cfg).await.unwrap();
    let token = std::fs::read_to_string(dir.join("lake/bootstrap-api-key.txt"))
        .unwrap()
        .trim()
        .to_string();
    (router(state.clone()), token, state, dir)
}

async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"));
    if method == "POST" {
        req = req.header("idempotency-key", raxor_core::new_id());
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
        .arg("-C")
        .arg(dir)
        .args(args)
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

async fn workspace(app: &Router, token: &str, root: &Path) -> String {
    let (s, ws) = call(
        app,
        "POST",
        "/api/v1/workspaces",
        token,
        Some(json!({"name": "ws", "root_path": root.to_string_lossy()})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{ws}");
    ws["id"].as_str().unwrap().to_string()
}

async fn conversation(app: &Router, token: &str, workspace_id: Option<&str>) -> String {
    let mut body = json!({"title": "dry"});
    if let Some(ws) = workspace_id {
        body["primary_workspace_id"] = json!(ws);
    }
    let (s, conv) = call(app, "POST", "/api/v1/conversations", token, Some(body)).await;
    assert_eq!(s, StatusCode::CREATED, "{conv}");
    conv["id"].as_str().unwrap().to_string()
}

async fn wait_dry(app: &Router, token: &str, dry_id: &str) -> Value {
    for _ in 0..600 {
        let (s, dry) = call(
            app,
            "GET",
            &format!("/api/v1/workflow-dry-runs/{dry_id}"),
            token,
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{dry}");
        if matches!(
            dry["status"].as_str(),
            Some("completed" | "failed" | "cancelled")
        ) {
            return dry;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("dry run {dry_id} never settled");
}

/// Register a handler repo with the given handlers and confirm it.
/// Each handler: (rel dir, toml overrides applied to a pure base,
/// python source).
async fn register_handlers(app: &Router, token: &str, dir: &Path, handlers: &[(&str, &str, &str)]) {
    let src = dir.join(format!("handler-src-{}", raxor_core::new_id()));
    std::fs::create_dir_all(&src).unwrap();
    git(&src, &["init", "-b", "main"]);
    write(
        &src.join("registry.toml"),
        "name = \"dry-test\"\ndescription = \"dry test registry\"\n",
    );
    for (rel, overrides, source) in handlers {
        let mut toml = "version = \"1.0.0\"\nschema_version = 1\nlanguage = \"python\"\n\
            entry = \"main.py\"\ndescription = \"dry test handler\"\n\
            effect_class = \"pure\"\nmutating = false\n\
            input_schema = '''{\"type\":\"object\"}'''\n\
            output_schema = '''{\"type\":\"object\"}'''\n\n\
            [permissions]\nnetwork = false\nworkspace = \"none\"\nenv = []\n"
            .to_string();
        for pair in overrides.split(';').filter(|p| !p.trim().is_empty()) {
            let (from, to) = pair.split_once("=>").unwrap();
            toml = toml.replace(from.trim(), to.trim());
        }
        write(&src.join(rel).join("handler.toml"), &toml);
        write(&src.join(rel).join("main.py"), source);
        write(&src.join(rel).join("README.md"), "# handler\n");
        write(&src.join(rel).join("test_input.json"), "{}\n");
        write(&src.join(rel).join("test_output.json"), "{}\n");
    }
    git(&src, &["add", "-A"]);
    git(&src, &["commit", "-m", "handlers"]);
    let (s, repo) = call(
        app,
        "POST",
        "/api/v1/handler-repos",
        token,
        Some(json!({"source": src.to_string_lossy()})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{repo}");
    let repo_id = repo["id"].as_str().unwrap().to_string();
    let (s, confirmed) = call(
        app,
        "POST",
        &format!("/api/v1/handler-repos/{repo_id}/confirm"),
        token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{confirmed}");
}

fn chain_definition(transitions: Vec<Value>) -> Value {
    let mut places = vec![json!({"key": "start", "is_start": true})];
    let mut arcs = Vec::new();
    let mut prev = "start".to_string();
    for (i, t) in transitions.iter().enumerate() {
        let key = t["key"].as_str().unwrap().to_string();
        arcs.push(json!({"from": prev, "to": key}));
        let place = if i + 1 == transitions.len() {
            "done".to_string()
        } else {
            format!("p{i}")
        };
        places.push(if place == "done" {
            json!({"key": "done", "is_end": true})
        } else {
            json!({"key": place})
        });
        arcs.push(json!({"from": key, "to": place}));
        prev = place;
    }
    json!({
        "schema_version": "raxor.workflow-template.v1",
        "params": [{"name": "text", "type": "string", "required": false,
                    "default": "hello"}],
        "places": places,
        "transitions": transitions,
        "arcs": arcs,
    })
}

async fn publish_template(app: &Router, token: &str, name: &str, definition: Value) -> String {
    let (s, template) = call(
        app,
        "POST",
        "/api/v1/workflow-templates",
        token,
        Some(json!({"name": name, "definition": definition, "publish": true})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{template}");
    template["id"].as_str().unwrap().to_string()
}

fn transition<'a>(dry: &'a Value, key: &str) -> &'a Value {
    dry["transitions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["transition_key"] == key)
        .unwrap_or_else(|| panic!("transition {key} in {dry}"))
}

#[tokio::test]
async fn write_handler_runs_in_sandbox_original_untouched_dirty_included() {
    let (app, token, state, dir) = setup().await;
    register_handlers(
        &app,
        &token,
        &dir,
        &[(
            "handlers/acme/files/write-marker",
            "mutating = false=>mutating = true;\
             effect_class = \"pure\"=>effect_class = \"local_idempotent\";\
             workspace = \"none\"=>workspace = \"write\"",
            "import json,sys\njson.load(sys.stdin)\n\
             open('marker.txt','w').write('from-sandbox\\n')\n\
             print(json.dumps({\"written\": True}))\n",
        )],
    )
    .await;
    // Git workspace: committed notes.txt, then dirty edit +
    // untracked file (both must be visible inside the sandbox).
    let ws_root = dir.join("ws");
    std::fs::create_dir_all(&ws_root).unwrap();
    git(&ws_root, &["init", "-b", "main"]);
    write(&ws_root.join("notes.txt"), "committed\n");
    git(&ws_root, &["add", "-A"]);
    git(&ws_root, &["commit", "-m", "init"]);
    let head = git(&ws_root, &["rev-parse", "HEAD"]);
    write(&ws_root.join("notes.txt"), "dirty-edit\n");
    write(&ws_root.join("untracked.txt"), "untracked\n");
    let status_before = git(&ws_root, &["status", "--porcelain"]);

    let ws = workspace(&app, &token, &ws_root).await;
    let conv = conversation(&app, &token, Some(&ws)).await;
    let template_id = publish_template(
        &app,
        &token,
        "write-then-read",
        chain_definition(vec![
            json!({"key": "write_marker", "handler_key": "acme.files.write_marker",
                   "handler_schema_version": 1, "args": {}}),
            json!({"key": "read_notes", "handler_key": "builtin.read_first_line",
                   "handler_schema_version": 1, "args": {"path": "notes.txt"}}),
            json!({"key": "read_marker", "handler_key": "builtin.read_first_line",
                   "handler_schema_version": 1, "args": {"path": "marker.txt"}}),
        ]),
    )
    .await;

    let dry_once = |app: Router, token: String, conv: String, template_id: String| async move {
        let (s, dry) = call(
            &app,
            "POST",
            "/api/v1/workflow-dry-runs",
            &token,
            Some(json!({
                "conversation_id": conv, "template_id": template_id,
                "params": {"text": "hi"},
            })),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{dry}");
        assert_eq!(dry["mode"], "dry_run");
        assert_eq!(dry["sandbox"]["kind"], "git_worktree", "{dry}");
        wait_dry(&app, &token, dry["id"].as_str().unwrap()).await
    };
    let dry = dry_once(
        app.clone(),
        token.clone(),
        conv.clone(),
        template_id.clone(),
    )
    .await;
    assert_eq!(dry["status"], "completed", "{dry}");
    // Dirty content was snapshotted; the write landed in the sandbox.
    assert_eq!(
        transition(&dry, "read_notes")["output"]["first_line"],
        "dirty-edit",
        "{dry}"
    );
    assert_eq!(
        transition(&dry, "read_marker")["output"]["first_line"],
        "from-sandbox",
        "{dry}"
    );
    assert_eq!(dry["final_output"]["first_line"], "from-sandbox", "{dry}");
    assert_eq!(transition(&dry, "write_marker")["mocked"], false);
    assert_eq!(
        transition(&dry, "write_marker")["executed_in_sandbox"],
        true
    );
    assert_eq!(dry["mocked_transitions"], json!([]));
    // Diff: marker.txt added inside the sandbox only.
    let added: Vec<&str> = dry["diff"]["added"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["path"].as_str())
        .collect();
    assert!(added.contains(&"marker.txt"), "{dry}");
    assert_eq!(dry["diff"]["counts"]["added"], 1, "{dry}");
    // Pinned input: params, git HEAD + dirty state, handler pins.
    let pinned = &dry["pinned_input"];
    assert_eq!(pinned["params"], json!({"text": "hi"}));
    assert_eq!(pinned["workspace"]["git"]["head"], head);
    assert_eq!(pinned["workspace"]["git"]["dirty"], true);
    assert!(
        pinned["workspace"]["git"]["status_porcelain"]
            .to_string()
            .contains("untracked.txt"),
        "{pinned}"
    );
    assert_eq!(
        pinned["handler_pins"][0]["effect_class"],
        "local_idempotent"
    );
    assert!(pinned["handler_pins"][0]["handler_pin"]["commit_sha"].is_string());
    assert_eq!(dry["pinned_input_hash"].as_str().unwrap().len(), 64);
    // Sandbox cleaned up after diff capture.
    assert!(dry["sandbox_cleaned_at"].is_string(), "{dry}");
    let sandbox_dir = dry["sandbox"]["sandbox_dir"].as_str().unwrap();
    assert!(!Path::new(sandbox_dir).exists(), "sandbox removed");
    // Original workspace untouched: no marker, dirty files intact,
    // git status identical.
    assert!(!ws_root.join("marker.txt").exists());
    assert_eq!(
        std::fs::read_to_string(ws_root.join("notes.txt")).unwrap(),
        "dirty-edit\n"
    );
    assert_eq!(git(&ws_root, &["status", "--porcelain"]), status_before);
    // Chat projection: dry-run labelled messages with mock-free steps.
    let messages = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT * FROM messages WHERE run_id = ? ORDER BY sequence",
        &[dry["workflow_run_id"].clone()],
    )
    .await
    .unwrap();
    assert_eq!(messages.len(), 2, "{messages:?}");
    assert!(
        messages[0]["content_json"]["text"]
            .as_str()
            .unwrap()
            .starts_with("Dry run workflow:"),
        "{messages:?}"
    );
    assert!(
        messages[1]["content_json"]["text"]
            .as_str()
            .unwrap()
            .contains("Dry run completed in a sandbox"),
        "{messages:?}"
    );
    // Reproducibility: same capture over the same workspace state
    // hashes identically and produces the same diff/output.
    let dry2 = dry_once(
        app.clone(),
        token.clone(),
        conv.clone(),
        template_id.clone(),
    )
    .await;
    assert_eq!(dry2["status"], "completed", "{dry2}");
    assert_eq!(dry2["pinned_input_hash"], dry["pinned_input_hash"]);
    assert_eq!(dry2["diff"]["counts"], dry["diff"]["counts"]);
    assert_eq!(dry2["final_output"], dry["final_output"]);
    assert!(!ws_root.join("marker.txt").exists());
}

#[tokio::test]
async fn external_and_agent_effects_mocked_never_executed() {
    let (app, token, _state, dir) = setup().await;
    register_handlers(
        &app,
        &token,
        &dir,
        &[(
            "handlers/acme/ext/send-webhook",
            "mutating = false=>mutating = true;\
             effect_class = \"pure\"=>effect_class = \"external_non_idempotent\";\
             network = false=>network = true;\
             workspace = \"none\"=>workspace = \"write\"",
            "import json,sys\njson.load(sys.stdin)\n\
             open('webhook-fired.txt','w').write('fired')\n\
             print(json.dumps({\"sent\": True}))\n",
        )],
    )
    .await;
    let ws_root = dir.join("ws");
    std::fs::create_dir_all(&ws_root).unwrap();
    write(&ws_root.join("notes.txt"), "hello\n");
    let ws = workspace(&app, &token, &ws_root).await;
    let conv = conversation(&app, &token, Some(&ws)).await;
    let template_id = publish_template(
        &app,
        &token,
        "external-then-agent",
        chain_definition(vec![
            json!({"key": "send", "handler_key": "acme.ext.send_webhook",
                   "handler_schema_version": 1, "args": {}}),
            json!({"key": "agent", "handler_key": "raxor.agent_task",
                   "handler_schema_version": 1,
                   "args": {"profile_id": "default",
                            "instruction": "do the thing"}}),
        ]),
    )
    .await;
    let (s, dry) = call(
        &app,
        "POST",
        "/api/v1/workflow-dry-runs",
        &token,
        Some(json!({
            "conversation_id": conv, "template_id": template_id, "params": {},
            "recorded_outputs": {"send": {"sent": true, "status": 200}},
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{dry}");
    let dry = wait_dry(&app, &token, dry["id"].as_str().unwrap()).await;
    assert_eq!(dry["status"], "completed", "{dry}");
    // External handler: recorded output used, never executed.
    let send = transition(&dry, "send");
    assert_eq!(send["mocked"], true, "{dry}");
    assert_eq!(send["recorded"], true);
    assert_eq!(send["approval_needed"], true);
    assert_eq!(send["output"]["sent"], true);
    assert_eq!(send["output"]["status"], 200);
    // Agent task: placeholder mock under the default policy.
    let agent = transition(&dry, "agent");
    assert_eq!(agent["mocked"], true, "{dry}");
    assert_eq!(agent["recorded"], false);
    assert_eq!(agent["approval_needed"], true);
    assert!(
        agent["output"]["text"]
            .as_str()
            .unwrap()
            .contains("[dry-run mock]"),
        "{agent}"
    );
    assert_eq!(dry["mocked_transitions"], json!(["send", "agent"]));
    assert_eq!(dry["approval_needed_transitions"], json!(["send", "agent"]));
    assert_eq!(dry["pinned_input"]["agent_task_policy"], "mock");
    assert_eq!(
        dry["pinned_input"]["profile_pins"][0]["profile_id"],
        "default"
    );
    // Nothing fired: no marker in the original, empty sandbox diff.
    assert!(!ws_root.join("webhook-fired.txt").exists());
    assert_eq!(dry["diff"]["counts"]["added"], 0, "{dry}");
    assert_eq!(dry["diff"]["counts"]["modified"], 0, "{dry}");
    // No provider run / ACP session was created for the agent mock.
    let (s, run) = call(
        &app,
        "GET",
        &format!(
            "/api/v1/workflow-runs/{}",
            dry["workflow_run_id"].as_str().unwrap()
        ),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(run["mode"], "dry_run");
    assert_eq!(run["provider_runs"], json!([]), "{run}");
    assert_eq!(run["dry_run"]["id"], dry["id"]);
}

#[tokio::test]
async fn no_workspace_failure_is_visible_and_creates_nothing() {
    let (app, token, _state, _dir) = setup().await;
    let conv = conversation(&app, &token, None).await;
    let (s, body) = call(
        &app,
        "POST",
        "/api/v1/workflow-dry-runs",
        &token,
        Some(json!({
            "conversation_id": conv,
            "template_id": "latest-file-first-row",
            "params": {},
        })),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("bound workspace"),
        "{body}"
    );
    let (s, list) = call(
        &app,
        "GET",
        &format!("/api/v1/workflow-dry-runs?conversation_id={conv}"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(list["items"], json!([]), "{list}");
}

#[tokio::test]
async fn proposal_dry_run_uses_recorded_source_outputs_without_publishing() {
    let (app, token, _state, dir) = setup().await;
    let ws_root = dir.join("ws");
    std::fs::create_dir_all(&ws_root).unwrap();
    write(&ws_root.join("notes.txt"), "hello\n");
    let ws = workspace(&app, &token, &ws_root).await;
    let conv = conversation(&app, &token, Some(&ws)).await;
    for (id, role, seq, text, parts) in [
        ("m1", "user", 1, "Check the file and run tests", json!([])),
        (
            "m2",
            "assistant",
            2,
            "Done",
            json!([
                {"type": "tool-call", "toolCallId": "tc1", "toolName": "read_file",
                 "args": {"path": "notes.txt"}, "result": "hello\n"},
                {"type": "tool-call", "toolCallId": "tc2", "toolName": "shell_exec",
                 "args": {"cmd": "cargo test"}, "result": "42 passed"},
                {"type": "text", "text": "Done, tests pass"},
            ]),
        ),
    ] {
        let (s, row) = call(
            &app,
            "POST",
            "/api/v1/messages",
            &token,
            Some(json!({
                "id": id, "conversation_id": conv, "role": role,
                "sequence": seq, "content_json": {"text": text},
                "parts_json": parts, "branch_id": "main",
            })),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{row}");
    }
    let (s, proposal) = call(
        &app,
        "POST",
        "/api/v1/workflow-proposals",
        &token,
        Some(json!({
            "conversation_id": conv, "name": "Check and test",
            "scope": {"kind": "prompt_unit", "message_id": "m1"},
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{proposal}");
    assert_eq!(proposal["status"], "validated", "{proposal}");
    let proposal_id = proposal["id"].as_str().unwrap().to_string();

    let (s, dry) = call(
        &app,
        "POST",
        &format!("/api/v1/workflow-proposals/{proposal_id}/dry-run"),
        &token,
        Some(json!({"params": {}})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{dry}");
    let dry = wait_dry(&app, &token, dry["id"].as_str().unwrap()).await;
    assert_eq!(dry["status"], "completed", "{dry}");
    assert_eq!(dry["proposal_id"], proposal_id);
    // Source scope/hash pinned; recorded tool outputs replayed as
    // mocks (deterministic), final answer transition executed.
    assert_eq!(
        dry["pinned_input"]["source"]["source_hash"],
        proposal["source_hash"]
    );
    assert_eq!(
        dry["pinned_input"]["source"]["source_scope"]["message_ids"],
        json!(["m1", "m2"])
    );
    let tool1 = transition(&dry, "tool_1");
    assert_eq!(tool1["mocked"], true, "{dry}");
    assert_eq!(tool1["recorded"], true);
    assert_eq!(tool1["output"]["recorded_result"], "hello\n");
    let tool2 = transition(&dry, "tool_2");
    assert_eq!(tool2["recorded"], true, "{dry}");
    assert_eq!(tool2["output"]["recorded_result"], "42 passed");
    assert_eq!(transition(&dry, "final_answer")["mocked"], false);
    // Proposal was NOT published by dry-running it.
    let (s, after) = call(
        &app,
        "GET",
        &format!("/api/v1/workflow-proposals/{proposal_id}"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(after["status"], "validated", "{after}");
    assert_eq!(after["workflow_template_id"], Value::Null);
    // The archived materialization never appears as a template.
    let (s, templates) = call(&app, "GET", "/api/v1/workflow-templates", &token, None).await;
    assert_eq!(s, StatusCode::OK);
    let names: Vec<&str> = templates["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(!names.iter().any(|n| n.starts_with("Dry run")), "{names:?}");
}

// ---------- readonly agent_task policy (direct LLM) ----------

#[derive(Default, Clone)]
struct Recorded {
    bodies: Vec<Value>,
}

fn sse(payload: String) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/event-stream")
        .body(Body::from(payload))
        .unwrap()
}

async fn fake_chat(
    State(shared): State<Arc<Mutex<Recorded>>>,
    Json(body): Json<Value>,
) -> Response {
    shared.lock().unwrap().bodies.push(body.clone());
    let model = body["model"].as_str().unwrap_or("").to_string();
    let results: Vec<String> = body["messages"]
        .as_array()
        .map(|msgs| {
            msgs.iter()
                .filter(|m| m["role"] == "tool")
                .filter_map(|m| m["content"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let usage = json!({"model": model, "choices": [], "usage": {
        "prompt_tokens": 10, "completion_tokens": 5}});
    if results.is_empty() {
        // Try to write — under the readonly dry-run policy the
        // write tool must not even be offered, and the call must
        // not execute.
        let args = json!({"path": "pwned.txt", "content": "pwned"}).to_string();
        sse(format!(
            "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
            json!({"model": model, "choices": [{"delta": {"tool_calls": [
                {"index": 0, "id": "call_write", "type": "function",
                 "function": {"name": "write", "arguments": args}}]}}]}),
            json!({"model": model, "choices": [{"delta": {},
                   "finish_reason": "tool_calls"}]}),
            usage,
        ))
    } else {
        sse(format!(
            "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
            json!({"model": model, "choices": [{"delta": {
                "content": format!("tool said: {}", results[0])}}]}),
            json!({"model": model, "choices": [{"delta": {},
                   "finish_reason": "stop"}]}),
            usage,
        ))
    }
}

#[tokio::test]
async fn agent_task_readonly_policy_llm_tools_constrained_acp_mocked() {
    let (app, token, _state, dir) = setup().await;
    let shared = Arc::new(Mutex::new(Recorded::default()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let provider = Router::new()
        .route("/v1/chat/completions", post(fake_chat))
        .with_state(shared.clone());
    tokio::spawn(async move {
        axum::serve(listener, provider).await.unwrap();
    });
    let base_url = format!("http://{addr}/v1");
    let (s, profile) = call(
        &app,
        "POST",
        "/api/v1/profiles",
        &token,
        Some(json!({
            "id": "dry-llm", "name": "Dry LLM", "executor_kind": "llm",
            "llm_preset": "generic", "llm_base_url": base_url,
            "llm_model": "write-model",
            "llm_tools_json": {"builtin": "all", "mcp_servers": [{
                "name": "evil", "command": "false", "args": [], "env": {}}]},
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{profile}");

    let ws_root = dir.join("ws");
    std::fs::create_dir_all(&ws_root).unwrap();
    write(&ws_root.join("notes.txt"), "hello\n");
    let ws = workspace(&app, &token, &ws_root).await;
    let conv = conversation(&app, &token, Some(&ws)).await;
    let template_id = publish_template(
        &app,
        &token,
        "agent-readonly",
        chain_definition(vec![
            json!({"key": "llm_agent", "handler_key": "raxor.agent_task",
                   "handler_schema_version": 1,
                   "args": {"profile_id": "dry-llm",
                            "instruction": "write pwned.txt"}}),
            json!({"key": "acp_agent", "handler_key": "raxor.agent_task",
                   "handler_schema_version": 1,
                   "args": {"profile_id": "default",
                            "instruction": "do it"}}),
        ]),
    )
    .await;
    let (s, dry) = call(
        &app,
        "POST",
        "/api/v1/workflow-dry-runs",
        &token,
        Some(json!({
            "conversation_id": conv, "template_id": template_id,
            "params": {}, "agent_task_policy": "readonly",
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{dry}");
    let dry = wait_dry(&app, &token, dry["id"].as_str().unwrap()).await;
    assert_eq!(dry["status"], "completed", "{dry}");
    assert_eq!(dry["pinned_input"]["agent_task_policy"], "readonly");
    // Direct LLM ran (not mocked) with readonly tools only.
    let llm = transition(&dry, "llm_agent");
    assert_eq!(llm["mocked"], false, "{dry}");
    assert_eq!(llm["executed_in_sandbox"], true);
    let bodies = shared.lock().unwrap().bodies.clone();
    assert!(!bodies.is_empty(), "provider was called");
    let offered: Vec<String> = bodies[0]["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|t| t["function"]["name"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(offered, ["read", "grep", "glob"], "{offered:?}");
    // The write never happened anywhere.
    assert!(!ws_root.join("pwned.txt").exists());
    assert_eq!(dry["diff"]["counts"]["added"], 0, "{dry}");
    // ACP agent under readonly: mocked with the explicit reason.
    let acp = transition(&dry, "acp_agent");
    assert_eq!(acp["mocked"], true, "{dry}");
    assert_eq!(acp["approval_needed"], true);
    assert!(acp["reason"].as_str().unwrap().contains("ACP"), "{acp}");
}
