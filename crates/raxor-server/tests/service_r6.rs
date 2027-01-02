//! RSI R6 acceptance (VM-verifiable part): long-running service
//! instances from a pinned script handler and from a published
//! template's script transition — lifecycle state machine,
//! port allocation/conflicts, health checks, bounded logs,
//! restart policies, local-only artifact preview with traversal
//! refusal, and restart reconciliation. Quotas ride the R4
//! sandbox policy (partial: rlimits under a sandboxed backend;
//! wall/output quotas do not kill services). L4 Mac
//! port/process evidence is still required for green
//! (docs/TEST-PROFILE.md).
use axum::{
    body::Body,
    http::{Request, StatusCode},
    Router,
};
use raxor_server::{build_state, config::Config, router, AppState};
use raxor_workflow::script_handler::{
    render_handler_toml, HandlerPermissions, ScriptLanguage, WorkspacePermission,
};
use raxor_workflow::template::EffectClass;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tower::ServiceExt;

async fn setup() -> (Router, String, AppState, PathBuf) {
    let dir = std::env::temp_dir().join(format!("raxor-r6-{}", raxor_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = Config {
        database_url: format!("sqlite://{}/raxor.db", dir.join("lake").display()),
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
) -> (StatusCode, Value, Vec<(String, String)>) {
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
    let headers = res
        .headers()
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_string()))
        .collect();
    let bytes = axum::body::to_bytes(res.into_body(), 16 << 20)
        .await
        .unwrap();
    let v: Value =
        serde_json::from_slice(&bytes).unwrap_or(json!({"raw": String::from_utf8_lossy(&bytes)}));
    (status, v, headers)
}

fn git(dir: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn write_handler(repo: &Path, name: &str, description: &str, source: &str) {
    let dir = repo.join("handlers/demo").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let toml = render_handler_toml(
        "1.0.0",
        ScriptLanguage::Python,
        description,
        EffectClass::Pure,
        false,
        &json!({"type": "object"}),
        &json!({"type": "object"}),
        &[],
        &HandlerPermissions {
            network: true,
            workspace: WorkspacePermission::None,
            env: vec![],
            secret_env: vec![],
        },
    );
    std::fs::write(dir.join("handler.toml"), toml).unwrap();
    std::fs::write(dir.join("main.py"), source).unwrap();
}

const WEB_SOURCE: &str = r#"
import json, os, sys
from http.server import BaseHTTPRequestHandler, HTTPServer
envelope = json.loads(sys.stdin.read() or "{}")
port = int(os.environ["PORT"])
artifact = os.environ["RAXOR_ARTIFACT_DIR"]
os.makedirs(artifact, exist_ok=True)
with open(os.path.join(artifact, "index.html"), "w") as f:
    f.write("<h1>fake service</h1>")
with open(os.path.join(artifact, "data.json"), "w") as f:
    json.dump({"params": envelope.get("params")}, f)
print(f"listening on {port}", flush=True)
class H(BaseHTTPRequestHandler):
    def do_GET(self):
        body = b"ok" if self.path == "/healthz" else b"hello service"
        self.send_response(200)
        self.send_header("content-type", "text/plain")
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *a):
        print("request", self.path, flush=True)
HTTPServer(("127.0.0.1", port), H).serve_forever()
"#;

const CHATTY_SOURCE: &str = r#"
import os
from http.server import BaseHTTPRequestHandler, HTTPServer
for i in range(600):
    print(f"line {i}", flush=True)
class H(BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200); self.end_headers(); self.wfile.write(b"ok")
    def log_message(self, *a): pass
HTTPServer(("127.0.0.1", int(os.environ["PORT"])), H).serve_forever()
"#;

async fn make_repo(app: &Router, token: &str, dir: &Path) -> String {
    let repo = dir.join("handlers-repo");
    std::fs::create_dir_all(&repo).unwrap();
    write_handler(&repo, "web", "fake web service", WEB_SOURCE);
    write_handler(&repo, "chatty", "chatty service", CHATTY_SOURCE);
    write_handler(
        &repo,
        "crash",
        "crashes",
        "import sys\nprint('boom', flush=True)\nsys.exit(3)\n",
    );
    write_handler(
        &repo,
        "sleep",
        "never listens",
        "import time\ntime.sleep(60)\n",
    );
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "r6@example.invalid"]);
    git(&repo, &["config", "user.name", "R6 Fixture"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-m", "service handlers"]);
    let (s, created, _) = call(
        app,
        "POST",
        "/api/v1/handler-repos",
        token,
        Some(json!({"name": "r6", "source": repo.to_string_lossy()})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{created}");
    let repo_id = created["id"].as_str().unwrap().to_string();
    let commit = created["pending_commit"].as_str().unwrap().to_string();
    let (s, confirmed, _) = call(
        app,
        "POST",
        &format!("/api/v1/handler-repos/{repo_id}/confirm"),
        token,
        Some(json!({"commit_sha": commit})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{confirmed}");
    repo_id
}

async fn wait_status(app: &Router, token: &str, id: &str, want: &[&str]) -> Value {
    for _ in 0..300 {
        let (s, got, _) = call(app, "GET", &format!("/api/v1/services/{id}"), token, None).await;
        assert_eq!(s, StatusCode::OK, "{got}");
        if want.contains(&got["status"].as_str().unwrap_or("")) {
            return got;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let (_, got, _) = call(app, "GET", &format!("/api/v1/services/{id}"), token, None).await;
    panic!("service {id} never reached {want:?}: {got}");
}

fn free_port() -> u16 {
    std::net::TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

async fn http_get(port: u16, path: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    stream
        .write_all(
            format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
    let mut buf = String::new();
    stream.read_to_string(&mut buf).await.unwrap();
    buf
}

#[tokio::test]
async fn r6_lifecycle_health_logs_ports_preview() {
    let (app, token, _state, dir) = setup().await;
    make_repo(&app, &token, &dir).await;

    // Create from handler, auto port.
    let (s, svc, _) = call(
        &app,
        "POST",
        "/api/v1/services",
        &token,
        Some(json!({
            "name": "web", "source": {"kind": "handler", "handler_key": "demo.web"},
            "params": {"greeting": "hi"},
            "health": {"type": "http", "path": "/healthz", "interval_ms": 200,
                       "startup_grace_ms": 10000},
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{svc}");
    assert_eq!(svc["status"], "created");
    let id = svc["id"].as_str().unwrap().to_string();
    let port = svc["port"].as_i64().unwrap() as u16;
    assert!(port >= 1024);

    // Invalid transitions are conflicts, not silent no-ops.
    let (s, e, _) = call(
        &app,
        "POST",
        &format!("/api/v1/services/{id}/stop"),
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{e}");

    // Duplicate allocation + externally-held port conflicts.
    let (s, e, _) = call(
        &app,
        "POST",
        "/api/v1/services",
        &token,
        Some(json!({
            "name": "dup", "source": {"kind": "handler", "handler_key": "demo.web"},
            "port": port,
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{e}");
    assert!(
        e["error"].as_str().unwrap().contains("port_conflict"),
        "{e}"
    );
    let held = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let held_port = held.local_addr().unwrap().port();
    let (s, e, _) = call(
        &app,
        "POST",
        "/api/v1/services",
        &token,
        Some(json!({
            "name": "held", "source": {"kind": "handler", "handler_key": "demo.web"},
            "port": held_port,
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{e}");
    assert!(
        e["error"].as_str().unwrap().contains("port_conflict"),
        "{e}"
    );
    drop(held);

    // Start -> running + healthy, serves on its port.
    let (s, started, _) = call(
        &app,
        "POST",
        &format!("/api/v1/services/{id}/start"),
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{started}");
    let running = wait_status(&app, &token, &id, &["running"]).await;
    assert_eq!(running["health_status"], "healthy", "{running}");
    assert!(running["pid"].as_i64().unwrap() > 0);
    assert!(http_get(port, "/").await.contains("hello service"));
    assert!(http_get(port, "/healthz").await.contains("ok"));

    // Delete while running is refused.
    let (s, e, _) = call(
        &app,
        "DELETE",
        &format!("/api/v1/services/{id}"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{e}");

    // Health + ports + logs + events endpoints.
    let (s, health, _) = call(
        &app,
        "GET",
        &format!("/api/v1/services/{id}/health"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{health}");
    assert_eq!(health["live_probe"]["ok"], true, "{health}");
    let (s, ports, _) = call(
        &app,
        "GET",
        &format!("/api/v1/services/{id}/ports"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{ports}");
    assert_eq!(ports["ports"][0]["port"], port);
    assert_eq!(ports["ports"][0]["listening_probe_free"], false);
    let (s, logs, _) = call(
        &app,
        "GET",
        &format!("/api/v1/services/{id}/logs"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{logs}");
    let lines: Vec<&str> = logs["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|l| l["line"].as_str())
        .collect();
    assert!(
        lines.iter().any(|l| l.contains("listening on")),
        "{lines:?}"
    );
    let (s, events, _) = call(
        &app,
        "GET",
        &format!("/api/v1/services/{id}/events"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{events}");
    assert!(
        events["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "status_running"),
        "{events}"
    );

    // Artifact preview: list, index, json, traversal refusal.
    let (s, artifacts, _) = call(
        &app,
        "GET",
        &format!("/api/v1/services/{id}/artifacts"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{artifacts}");
    let paths: Vec<&str> = artifacts["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["path"].as_str())
        .collect();
    assert!(
        paths.contains(&"index.html") && paths.contains(&"data.json"),
        "{paths:?}"
    );
    let (s, preview, headers) = call(
        &app,
        "GET",
        &format!("/api/v1/services/{id}/preview/"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{preview}");
    assert!(
        preview["raw"].as_str().unwrap().contains("fake service"),
        "{preview}"
    );
    assert!(
        headers
            .iter()
            .any(|(k, v)| k == "content-type" && v.contains("text/html")),
        "{headers:?}"
    );
    assert!(
        headers
            .iter()
            .any(|(k, v)| k == "x-content-type-options" && v == "nosniff"),
        "{headers:?}"
    );
    let (s, data, _) = call(
        &app,
        "GET",
        &format!("/api/v1/services/{id}/preview/data.json"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{data}");
    assert_eq!(data["params"]["greeting"], "hi", "{data}");
    for bad in [
        "../bootstrap-api-key.txt",
        "%2e%2e/bootstrap-api-key.txt",
        "..%2fbootstrap-api-key.txt",
    ] {
        let (s, e, _) = call(
            &app,
            "GET",
            &format!("/api/v1/services/{id}/preview/{bad}"),
            &token,
            None,
        )
        .await;
        assert!(
            s == StatusCode::BAD_REQUEST || s == StatusCode::NOT_FOUND,
            "{bad} -> {s} {e}"
        );
    }

    // Restart: same port, count increments, healthy again.
    let (s, restarted, _) = call(
        &app,
        "POST",
        &format!("/api/v1/services/{id}/restart"),
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{restarted}");
    let running = wait_status(&app, &token, &id, &["running"]).await;
    assert_eq!(running["port"], port);
    assert!(running["restart_count"].as_i64().unwrap() >= 1, "{running}");
    assert!(http_get(port, "/").await.contains("hello service"));

    // Stop -> stopped, port free; delete frees allocation.
    let (s, stopped, _) = call(
        &app,
        "POST",
        &format!("/api/v1/services/{id}/stop"),
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{stopped}");
    assert_eq!(stopped["status"], "stopped", "{stopped}");
    assert!(raxor_server::services::port_free(port));
    let (s, deleted, _) = call(
        &app,
        "DELETE",
        &format!("/api/v1/services/{id}"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{deleted}");
    assert_eq!(deleted["port_freed"], port);
    let (s, svc2, _) = call(
        &app,
        "POST",
        "/api/v1/services",
        &token,
        Some(json!({
            "name": "web2", "source": {"kind": "handler", "handler_key": "demo.web"},
            "port": port,
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{svc2}");
}

#[tokio::test]
async fn r6_template_source_crash_restart_and_health_timeout() {
    let (app, token, state, dir) = setup().await;
    make_repo(&app, &token, &dir).await;

    // Template whose script transition is the service.
    let (s, tpl, _) = call(
        &app,
        "POST",
        "/api/v1/workflow-templates",
        &token,
        Some(json!({
            "name": "Web service template", "publish": true,
            "definition": {
                "schema_version": "raxor.workflow-template.v1",
                "params": [],
                "places": [{"key": "start", "is_start": true}, {"key": "done", "is_end": true}],
                "transitions": [{"key": "serve", "handler_key": "demo.web", "args": {}}],
                "arcs": [{"from": "start", "to": "serve"}, {"from": "serve", "to": "done"}],
            },
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{tpl}");
    let template_id = tpl["id"].as_str().unwrap().to_string();
    let (s, svc, _) = call(
        &app,
        "POST",
        "/api/v1/services",
        &token,
        Some(json!({
            "name": "from-template",
            "source": {"kind": "template", "template_id": template_id},
            "health": {"type": "http", "path": "/healthz", "interval_ms": 200,
                       "startup_grace_ms": 10000},
            "port": free_port(),
            "auto_start": true,
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{svc}");
    assert_eq!(svc["source"]["transition_key"], "serve", "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    let running = wait_status(&app, &token, &id, &["running"]).await;
    assert_eq!(running["health_status"], "healthy");
    let (s, stopped, _) = call(
        &app,
        "POST",
        &format!("/api/v1/services/{id}/stop"),
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{stopped}");
    assert_eq!(stopped["status"], "stopped");

    // Builtin-only template cannot be a service.
    let (s, tpl2, _) = call(
        &app,
        "POST",
        "/api/v1/workflow-templates",
        &token,
        Some(json!({
            "name": "Builtin only", "publish": true,
            "definition": {
                "schema_version": "raxor.workflow-template.v1", "params": [],
                "places": [{"key": "start", "is_start": true}, {"key": "done", "is_end": true}],
                "transitions": [{"key": "map", "handler_key": "builtin.map",
                                 "args": {"set": {"text": "x"}}}],
                "arcs": [{"from": "start", "to": "map"}, {"from": "map", "to": "done"}],
            },
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{tpl2}");
    let (s, e, _) = call(
        &app,
        "POST",
        "/api/v1/services",
        &token,
        Some(json!({
            "name": "nope",
            "source": {"kind": "template", "template_id": tpl2["id"]},
        })),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");

    // Crash loop: on_failure with max_restarts=2 ends failed.
    let (s, crash, _) = call(
        &app,
        "POST",
        "/api/v1/services",
        &token,
        Some(json!({
            "name": "crash", "source": {"kind": "handler", "handler_key": "demo.crash"},
            "health": {"type": "none"},
            "restart_policy": "on_failure", "max_restarts": 2,
            "port": free_port(),
            "auto_start": true,
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{crash}");
    let crash_id = crash["id"].as_str().unwrap().to_string();
    let failed = wait_status(&app, &token, &crash_id, &["failed"]).await;
    assert_eq!(failed["restart_count"], 2, "{failed}");
    assert_eq!(failed["exit_code"], 3, "{failed}");

    // Health timeout: never listens -> failed after grace.
    let (s, sleepy, _) = call(
        &app,
        "POST",
        "/api/v1/services",
        &token,
        Some(json!({
            "name": "sleepy", "source": {"kind": "handler", "handler_key": "demo.sleep"},
            "health": {"type": "http", "path": "/healthz", "interval_ms": 200,
                       "timeout_ms": 200, "startup_grace_ms": 1500},
            "port": free_port(),
            "auto_start": true,
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{sleepy}");
    let sleepy_id = sleepy["id"].as_str().unwrap().to_string();
    let failed = wait_status(&app, &token, &sleepy_id, &["failed"]).await;
    assert!(
        failed["last_error"]
            .as_str()
            .unwrap()
            .contains("startup health"),
        "{failed}"
    );
    assert!(raxor_server::services::port_free(
        failed["port"].as_i64().unwrap() as u16
    ));

    // Reconciliation: a row last seen running with no live
    // supervisor becomes failed with an audit event.
    let (s, orphan, _) = call(
        &app,
        "POST",
        "/api/v1/services",
        &token,
        Some(json!({
            "name": "orphan", "source": {"kind": "handler", "handler_key": "demo.web"},
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{orphan}");
    let orphan_id = orphan["id"].as_str().unwrap().to_string();
    raxor_server::db::execute(
        &state.pool,
        "UPDATE service_instances SET status = 'running', pid = 424242 WHERE id = ?",
        &[json!(orphan_id)],
    )
    .await
    .unwrap();
    raxor_server::services::reconcile_on_startup(&state).await;
    let (s, got, _) = call(
        &app,
        "GET",
        &format!("/api/v1/services/{orphan_id}"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{got}");
    assert_eq!(got["status"], "failed", "{got}");
    assert!(
        got["last_error"].as_str().unwrap().contains("not adopted"),
        "{got}"
    );
}

#[tokio::test]
async fn r6_bounded_logs() {
    let (app, token, _state, dir) = setup().await;
    make_repo(&app, &token, &dir).await;
    let (s, svc, _) = call(
        &app,
        "POST",
        "/api/v1/services",
        &token,
        Some(json!({
            "name": "chatty", "source": {"kind": "handler", "handler_key": "demo.chatty"},
            "health": {"type": "http", "path": "/", "interval_ms": 200,
                       "startup_grace_ms": 10000},
            "port": free_port(),
            "auto_start": true,
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    wait_status(&app, &token, &id, &["running"]).await;
    // Give the reader a moment to drain + prune.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let (s, logs, _) = call(
        &app,
        "GET",
        &format!("/api/v1/services/{id}/logs?tail=500"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{logs}");
    let items = logs["items"].as_array().unwrap();
    assert!(items.len() <= 500, "retained {} lines", items.len());
    assert_eq!(logs["retention_lines"], 500);
    let (s, stopped, _) = call(
        &app,
        "POST",
        &format!("/api/v1/services/{id}/stop"),
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{stopped}");
    assert_eq!(stopped["status"], "stopped");
}
