//! RSI R7 acceptance (VM-verifiable part): federated marketplace
//! discovery over a local bare git repo, a local index file, and
//! a local http index. Covers refresh and cache, search and
//! filter, provenance and trust labels, preview handoff to the
//! R5 grant review (discovery and preview never install), update
//! detection, and stale-cache behaviour on refresh failure.
//! Green additionally requires L5 (one real external package);
//! X7 only if a central host is ever wanted (docs/MARKETPLACE.md).
use axum::{
    body::Body,
    http::{Request, StatusCode},
    Router,
};
use raxor_server::{build_state, config::Config, router, AppState};
use raxor_workflow::package::{
    build_bundle, PackageContents, PackageHandler, PackagePrompt, PackageSkill, PackageTemplate,
    PACKAGE_PIN_REGISTRY,
};
use raxor_workflow::script_handler::{
    parse_handler_toml, render_handler_toml, source_hash, HandlerPermissions, ScriptLanguage,
    WorkspacePermission,
};
use raxor_workflow::template::{latest_file_first_row_definition, EffectClass, HandlerPin};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use tower::ServiceExt;

async fn setup() -> (Router, String, AppState, PathBuf) {
    let dir = std::env::temp_dir().join(format!("raxor-r7-{}", raxor_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = Config {
        database_url: format!("sqlite://{}/raxor.db", dir.display()),
        lake_dir: dir.join("lake"),
        admin_api_key: Some("admin-test".into()),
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
    let bytes = axum::body::to_bytes(res.into_body(), 16 << 20)
        .await
        .unwrap();
    let v: Value =
        serde_json::from_slice(&bytes).unwrap_or(json!({"raw": String::from_utf8_lossy(&bytes)}));
    (status, v)
}

fn git(dir: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "R7 Test")
        .env("GIT_AUTHOR_EMAIL", "r7@example.invalid")
        .env("GIT_COMMITTER_NAME", "R7 Test")
        .env("GIT_COMMITTER_EMAIL", "r7@example.invalid")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Signed third-party bundle: prompt + skill (pure data).
fn greet_bundle(version: &str, sign: bool) -> Value {
    let mut bundle = build_bundle(
        "com.example.greet",
        version,
        "greeting pack",
        Some("alice"),
        "2026-12-26T00:00:00Z",
        json!({"source": "r7-test"}),
        PackageContents {
            skills: vec![PackageSkill {
                name: "greet-skill".into(),
                description: "greet".into(),
                body: "Greet warmly.".into(),
            }],
            prompts: vec![PackagePrompt {
                title: "Greet prompt".into(),
                body: format!("Say hello ({version})."),
            }],
            ..Default::default()
        },
    );
    if sign {
        bundle.sign(&[9u8; 32], Some("alice"), "2026-12-26T00:00:00Z");
    }
    serde_json::to_value(bundle).unwrap()
}

/// Signed bundle whose handler declares network (filter fodder).
fn net_bundle() -> Value {
    let toml = render_handler_toml(
        "1.0.0",
        ScriptLanguage::Python,
        "echo with network",
        EffectClass::LocalIdempotent,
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
    let spec = parse_handler_toml(&toml, "handlers/com.example/net-echo").unwrap();
    let source = "import json,sys\njson.load(sys.stdin)\nprint(json.dumps({\"ok\": True}))\n";
    let mut def = latest_file_first_row_definition(".", false);
    def.params.clear();
    def.transitions.truncate(1);
    def.places.truncate(2);
    def.places[1].is_end = true;
    def.arcs
        .retain(|a| a.from == "start" || a.to == "latest_found");
    def.transitions[0].handler_key = spec.handler_key.clone();
    def.transitions[0].handler_pin = Some(HandlerPin {
        registry_id: PACKAGE_PIN_REGISTRY.into(),
        version: spec.version.clone(),
        commit_sha: PACKAGE_PIN_REGISTRY.into(),
        source_hash: source_hash(source, &toml),
    });
    let mut bundle = build_bundle(
        "com.example.net-echo",
        "1.0.0",
        "network echo demo",
        Some("bob"),
        "2026-12-26T00:00:00Z",
        json!({"source": "r7-test"}),
        PackageContents {
            templates: vec![PackageTemplate {
                name: "Net echo".into(),
                description: None,
                definition: def,
            }],
            handlers: vec![PackageHandler {
                spec,
                source: source.into(),
                handler_toml: toml,
                readme: None,
            }],
            ..Default::default()
        },
    );
    bundle.sign(&[5u8; 32], Some("bob"), "2026-12-26T00:00:00Z");
    serde_json::to_value(bundle).unwrap()
}

fn index_entry(name: &str, version: &str, bundle_ref: Value, tags: &[&str]) -> Value {
    json!({
        "name": name, "version": version,
        "description": format!("{name} description"),
        "author": "alice",
        "tags": tags,
        "license": "MIT",
        "bundle": bundle_ref,
    })
}

fn write_index(dir: &Path, packages: Vec<Value>) {
    let index = json!({
        "schema": "raxor.marketplace-index.v1",
        "name": "r7 test index",
        "packages": packages,
    });
    std::fs::write(
        dir.join("raxor-index.json"),
        serde_json::to_string_pretty(&index).unwrap(),
    )
    .unwrap();
}

async fn entries(app: &Router, token: &str, query: &str) -> Vec<Value> {
    let (s, body) = call(
        app,
        "GET",
        &format!("/api/v1/marketplace/entries{query}"),
        token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    body["items"].as_array().unwrap().clone()
}

#[tokio::test]
async fn git_bare_repo_discovery_preview_install_update() {
    let (app, token, _state, dir) = setup().await;

    // Publish an index + bundles in a work repo, clone --bare:
    // the federated source is the bare repo path.
    let work = dir.join("publisher");
    std::fs::create_dir_all(work.join("packages")).unwrap();
    std::fs::write(
        work.join("packages/greet-1.0.0.json"),
        greet_bundle("1.0.0", true).to_string(),
    )
    .unwrap();
    std::fs::write(
        work.join("packages/net-echo-1.0.0.json"),
        net_bundle().to_string(),
    )
    .unwrap();
    write_index(
        &work,
        vec![
            index_entry(
                "com.example.greet",
                "1.0.0",
                json!({"path": "packages/greet-1.0.0.json"}),
                &["greeting", "demo"],
            ),
            index_entry(
                "com.example.net-echo",
                "1.0.0",
                json!({"path": "packages/net-echo-1.0.0.json"}),
                &["network"],
            ),
        ],
    );
    git(&work, &["init", "-b", "main"]);
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-m", "publish index v1"]);
    let bare = dir.join("index.git");
    git(
        &dir,
        &[
            "clone",
            "--bare",
            work.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    git(&work, &["remote", "add", "origin", bare.to_str().unwrap()]);

    // Add the source: refresh runs immediately.
    let (s, source) = call(
        &app,
        "POST",
        "/api/v1/marketplace/sources",
        &token,
        Some(json!({
            "name": "example index", "kind": "git",
            "location": bare.to_str().unwrap(),
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{source}");
    assert_eq!(source["status"], "ok", "{source}");
    assert_eq!(source["entry_count"], 2, "{source}");
    assert!(source["commit_sha"].as_str().unwrap().len() >= 7);
    assert_eq!(source["index_name"], "r7 test index");
    let source_id = source["id"].as_str().unwrap().to_string();

    // Duplicate source is a conflict.
    let (s, dup) = call(
        &app,
        "POST",
        "/api/v1/marketplace/sources",
        &token,
        Some(json!({"kind": "git", "location": bare.to_str().unwrap()})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{dup}");

    // Discovery: all, search, tag, effect/network, trust filters.
    assert_eq!(entries(&app, &token, "").await.len(), 2);
    let found = entries(&app, &token, "?q=greet").await;
    assert_eq!(found.len(), 1, "{found:?}");
    let greet = &found[0];
    assert_eq!(greet["name"], "com.example.greet");
    assert_eq!(greet["trust_label"], "signed_unknown_signer");
    assert_eq!(greet["signature_status"], "valid");
    assert_eq!(greet["signer"], "alice");
    assert!(greet["signer_fingerprint"].as_str().unwrap().len() == 16);
    assert!(greet["digest"].as_str().unwrap().len() == 64);
    assert_eq!(greet["installable"], true);
    assert_eq!(greet["install_relation"], "not_installed");
    assert_eq!(greet["source"]["kind"], "git");
    assert_eq!(greet["source"]["location"], bare.to_str().unwrap());
    assert!(greet["declared_effects"]
        .as_str()
        .unwrap()
        .contains("effect:pure"));
    assert_eq!(entries(&app, &token, "?tag=network").await.len(), 1);
    assert_eq!(entries(&app, &token, "?network=true").await.len(), 1);
    assert_eq!(
        entries(&app, &token, "?effect=local_idempotent")
            .await
            .len(),
        1
    );
    assert_eq!(entries(&app, &token, "?trust=signed").await.len(), 2);
    assert_eq!(entries(&app, &token, "?installable=true").await.len(), 2);
    assert_eq!(entries(&app, &token, "?q=no-such-thing").await.len(), 0);

    // Preview handoff: R5 preview + bundle, and nothing installs.
    let entry_id = greet["id"].as_str().unwrap().to_string();
    let (s, handoff) = call(
        &app,
        "POST",
        &format!("/api/v1/marketplace/entries/{entry_id}/preview"),
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{handoff}");
    assert_eq!(handoff["preview"]["name"], "com.example.greet");
    assert_eq!(handoff["preview"]["installable"], true);
    assert_eq!(handoff["preview"]["signer_trust"], "unknown_signer");
    assert_eq!(handoff["handoff"]["auto_install"], false);
    assert_eq!(handoff["bundle"]["manifest"]["name"], "com.example.greet");
    let (s, pkgs) = call(&app, "GET", "/api/v1/packages", &token, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        pkgs["items"].as_array().unwrap().len(),
        0,
        "discovery/preview must never auto-install: {pkgs}"
    );

    // Install through the R5 grant review with the handed-off bundle.
    let (s, installed) = call(
        &app,
        "POST",
        "/api/v1/packages/install",
        &token,
        Some(json!({
            "bundle": handoff["bundle"],
            "decision": "approve",
            "granted_capabilities": handoff["preview"]["requested_grants"],
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{installed}");
    assert_eq!(installed["status"], "installed");
    let install_id = installed["id"].as_str().unwrap().to_string();
    let found = entries(&app, &token, "?q=greet").await;
    assert_eq!(found[0]["install_relation"], "installed_same");

    // Publisher ships 1.1.0; refresh picks it up from the bare
    // repo and flags the update (still no auto-install/update).
    std::fs::write(
        work.join("packages/greet-1.1.0.json"),
        greet_bundle("1.1.0", true).to_string(),
    )
    .unwrap();
    write_index(
        &work,
        vec![
            index_entry(
                "com.example.greet",
                "1.0.0",
                json!({"path": "packages/greet-1.0.0.json"}),
                &["greeting"],
            ),
            index_entry(
                "com.example.greet",
                "1.1.0",
                json!({"path": "packages/greet-1.1.0.json"}),
                &["greeting"],
            ),
            index_entry(
                "com.example.net-echo",
                "1.0.0",
                json!({"path": "packages/net-echo-1.0.0.json"}),
                &["network"],
            ),
        ],
    );
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-m", "publish greet 1.1.0"]);
    git(&work, &["push", "origin", "main"]);
    let (s, refreshed) = call(
        &app,
        "POST",
        &format!("/api/v1/marketplace/sources/{source_id}/refresh"),
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{refreshed}");
    assert_eq!(refreshed["status"], "ok");
    assert_eq!(refreshed["entry_count"], 3);
    let found = entries(&app, &token, "?q=greet&sort=version").await;
    assert_eq!(found.len(), 2);
    assert_eq!(found[0]["version"], "1.1.0");
    assert_eq!(found[0]["install_relation"], "update_available");
    let (s, pkgs) = call(&app, "GET", "/api/v1/packages", &token, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(pkgs["items"][0]["version"], "1.0.0", "no auto-update");

    // Update through the same grant review.
    let update_entry = found[0]["id"].as_str().unwrap().to_string();
    let (s, handoff) = call(
        &app,
        "POST",
        &format!("/api/v1/marketplace/entries/{update_entry}/preview"),
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{handoff}");
    assert_eq!(handoff["preview"]["relation"], "update");
    let (s, updated) = call(
        &app,
        "POST",
        &format!("/api/v1/packages/{install_id}/update"),
        &token,
        Some(json!({
            "bundle": handoff["bundle"],
            "decision": "approve",
            "granted_capabilities": handoff["preview"]["requested_grants"],
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{updated}");
    assert_eq!(updated["version"], "1.1.0");

    // Removing the source drops discovery cache, not the install.
    let (s, _) = call(
        &app,
        "DELETE",
        &format!("/api/v1/marketplace/sources/{source_id}"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(entries(&app, &token, "").await.len(), 0);
    let (s, pkgs) = call(&app, "GET", "/api/v1/packages", &token, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(pkgs["items"][0]["status"], "installed");
}

#[tokio::test]
async fn file_and_http_sources_trust_and_stale_cache() {
    let (app, token, _state, dir) = setup().await;

    // File source: inline unsigned bundle, a digest-mismatched
    // signed bundle, and an escaping bundle path. All three are
    // listed with errors; none is installable.
    let file_dir = dir.join("file-index");
    std::fs::create_dir_all(&file_dir).unwrap();
    let mut mismatch = index_entry(
        "com.example.greet",
        "2.0.0",
        json!({"bundle": greet_bundle("2.0.0", true)}),
        &["demo"],
    );
    mismatch["digest"] = json!("0".repeat(64));
    write_index(
        &file_dir,
        vec![
            index_entry(
                "com.example.greet",
                "1.0.0",
                json!({"bundle": greet_bundle("1.0.0", false)}),
                &["demo"],
            ),
            mismatch,
            index_entry(
                "com.example.escape",
                "1.0.0",
                json!({"path": "../outside.json"}),
                &[],
            ),
        ],
    );
    let (s, source) = call(
        &app,
        "POST",
        "/api/v1/marketplace/sources",
        &token,
        Some(json!({
            "name": "file index", "kind": "file",
            "location": file_dir.to_str().unwrap(),
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{source}");
    assert_eq!(source["status"], "ok", "{source}");
    assert_eq!(source["entry_count"], 3);
    let file_source_id = source["id"].as_str().unwrap().to_string();

    let all = entries(&app, &token, "").await;
    assert_eq!(all.len(), 3, "{all:?}");
    let by_version = |v: &str| {
        all.iter()
            .find(|e| e["name"] == "com.example.greet" && e["version"] == v)
            .unwrap()
            .clone()
    };
    let unsigned = by_version("1.0.0");
    assert_eq!(unsigned["trust_label"], "unsigned");
    assert_eq!(unsigned["installable"], false);
    assert!(unsigned["trust_label_text"]
        .as_str()
        .unwrap()
        .contains("refused"));
    let mismatched = by_version("2.0.0");
    assert_eq!(mismatched["installable"], false);
    assert!(mismatched["errors"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["code"] == "digest_mismatch"));
    let escape = all
        .iter()
        .find(|e| e["name"] == "com.example.escape")
        .unwrap();
    assert_eq!(escape["installable"], false);
    assert!(escape["errors"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["code"] == "entry_bundle_path"));
    assert_eq!(entries(&app, &token, "?installable=true").await.len(), 0);
    assert_eq!(entries(&app, &token, "?trust=unsigned").await.len(), 1);

    // Refresh failure keeps the cache (labelled by source error),
    // never silently empties discovery.
    std::fs::rename(
        file_dir.join("raxor-index.json"),
        file_dir.join("gone.json"),
    )
    .unwrap();
    let (s, refreshed) = call(
        &app,
        "POST",
        &format!("/api/v1/marketplace/sources/{file_source_id}/refresh"),
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{refreshed}");
    assert_eq!(refreshed["status"], "error");
    assert!(refreshed["last_error"].as_str().unwrap().len() > 3);
    assert_eq!(entries(&app, &token, "").await.len(), 3, "cache retained");

    // HTTP source: index + bundle path resolved against the
    // index URL, served by a tiny local server.
    let bundle_text = greet_bundle("3.0.0", true).to_string();
    let index_text = json!({
        "schema": "raxor.marketplace-index.v1",
        "name": "http index",
        "packages": [index_entry(
            "com.example.greet", "3.0.0",
            json!({"path": "bundles/greet.json"}), &["http"],
        )],
    })
    .to_string();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let body = if req.contains("/bundles/greet.json") {
                bundle_text.clone()
            } else {
                index_text.clone()
            };
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                 content-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
        }
    });
    let (s, source) = call(
        &app,
        "POST",
        "/api/v1/marketplace/sources",
        &token,
        Some(json!({
            "name": "http index", "kind": "http",
            "location": format!("http://127.0.0.1:{port}/raxor-index.json"),
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{source}");
    assert_eq!(source["status"], "ok", "{source}");
    let http_entries = entries(&app, &token, "?tag=http").await;
    assert_eq!(http_entries.len(), 1);
    assert_eq!(http_entries[0]["version"], "3.0.0");
    assert_eq!(http_entries[0]["installable"], true);
    assert_eq!(http_entries[0]["source"]["kind"], "http");

    // Invalid sources are refused before any fetch.
    for body in [
        json!({"kind": "central", "location": "https://example.com"}),
        json!({"kind": "git", "location": "ext::sh -c evil"}),
        json!({"kind": "http", "location": "https://u:p@example.com/i.json"}),
        json!({"kind": "file", "location": "/tmp/x", "index_path": "../i.json"}),
    ] {
        let (s, resp) = call(
            &app,
            "POST",
            "/api/v1/marketplace/sources",
            &token,
            Some(body),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{resp}");
    }

    // Non-GET marketplace needs approve scope; reads stay read.
    let (s, key) = call(
        &app,
        "POST",
        "/api/v1/api-keys",
        &token,
        Some(json!({"name": "reader", "scopes": ["read", "run"]})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{key}");
    let reader = key["token"].as_str().unwrap().to_string();
    let (s, _) = call(
        &app,
        "POST",
        "/api/v1/marketplace/sources",
        &reader,
        Some(json!({"kind": "file", "location": file_dir.to_str().unwrap()})),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = call(&app, "GET", "/api/v1/marketplace/entries", &reader, None).await;
    assert_eq!(s, StatusCode::OK);
}
