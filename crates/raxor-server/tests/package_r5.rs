//! RSI R5 acceptance (VM-verifiable part): signed package
//! export/preview/install/update/remove, install as grant
//! review (declared vs granted, approve/deny), tamper and
//! unsigned rejection, exceed-declared grant rejection, and
//! runtime enforcement that an installed package cannot exceed
//! its granted capabilities. Enforcement evidence inherits the
//! R4 L4 sandbox escape gate; X6 custody is the local-key
//! default (docs/PACKAGES.md).
use axum::{
    body::Body,
    http::{Request, StatusCode},
    Router,
};
use raxor_server::{build_state, config::Config, router, AppState};
use raxor_workflow::package::{
    build_bundle, PackageContents, PackageHandler, PackagePrompt, PackageTemplate,
    PACKAGE_PIN_REGISTRY,
};
use raxor_workflow::script_handler::{
    parse_handler_toml, render_handler_toml, source_hash, HandlerPermissions, ScriptLanguage,
    WorkspacePermission,
};
use raxor_workflow::template::{latest_file_first_row_definition, EffectClass, HandlerPin};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tower::ServiceExt;

async fn setup() -> (Router, String, AppState, PathBuf) {
    let dir = std::env::temp_dir().join(format!("raxor-r5-{}", raxor_core::new_id()));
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

fn map_definition(text: &str) -> Value {
    json!({
        "schema_version": "raxor.workflow-template.v1",
        "params": [{"name": "prompt", "type": "string", "required": false,
                    "default": "hi"}],
        "places": [{"key": "start", "is_start": true},
                   {"key": "done", "is_end": true}],
        "transitions": [{"key": "map", "handler_key": "builtin.map",
                         "args": {"set": {"text": text}}}],
        "arcs": [{"from": "start", "to": "map"},
                 {"from": "map", "to": "done"}],
    })
}

async fn conversation(app: &Router, token: &str) -> String {
    let (s, conv) = call(
        app,
        "POST",
        "/api/v1/conversations",
        token,
        Some(json!({"title": "r5"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{conv}");
    conv["id"].as_str().unwrap().to_string()
}

async fn run_and_wait(app: &Router, token: &str, conv: &str, template_id: &str) -> Value {
    let (s, run) = call(
        app,
        "POST",
        "/api/v1/workflow-runs",
        token,
        Some(json!({"conversation_id": conv, "template_id": template_id,
                    "params": {}})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{run}");
    let run_id = run["workflow_run_id"].as_str().unwrap().to_string();
    for _ in 0..200 {
        let (s, got) = call(
            app,
            "GET",
            &format!("/api/v1/workflow-runs/{run_id}"),
            token,
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{got}");
        if matches!(
            got["status"].as_str(),
            Some("completed" | "failed" | "cancelled")
        ) {
            return got;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("run {run_id} never settled");
}

/// A signed third-party-style bundle: template -> network-declaring
/// python handler + prompt. Declared grants include `network`.
fn network_bundle(version: &str, prompt_body: &str) -> Value {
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
        version,
        "network echo demo",
        Some("third-party"),
        "2026-12-26T00:00:00Z",
        json!({"source": "test"}),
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
            skills: vec![],
            prompts: vec![PackagePrompt {
                title: "Net echo prompt".into(),
                body: prompt_body.into(),
            }],
        },
    );
    bundle.sign(&[3u8; 32], Some("third-party"), "2026-12-26T00:00:00Z");
    serde_json::to_value(bundle).unwrap()
}

#[tokio::test]
async fn export_preview_install_run_remove() {
    let (app, token, state, dir) = setup().await;

    // Signing key: generate once, refuse overwrite, public only.
    let (s, key) = call(&app, "GET", "/api/v1/packages/signing-key", &token, None).await;
    assert_eq!(s, StatusCode::OK, "{key}");
    assert_eq!(key["exists"], false, "{key}");
    let (s, key) = call(
        &app,
        "POST",
        "/api/v1/packages/signing-key/generate",
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{key}");
    assert_eq!(key["exists"], true);
    assert_eq!(key["source"], "lake_key_file");
    let fingerprint = key["fingerprint"].as_str().unwrap().to_string();
    let (s, again) = call(
        &app,
        "POST",
        "/api/v1/packages/signing-key/generate",
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{again}");
    let key_file = dir.join("lake/keys/package-signing.ed25519");
    let seed_hex = std::fs::read_to_string(&key_file).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&key_file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    // Author a template + prompt, export as a signed package.
    let (s, tpl) = call(
        &app,
        "POST",
        "/api/v1/workflow-templates",
        &token,
        Some(
            json!({"name": "Greet", "definition": map_definition("hello"),
                    "publish": true}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{tpl}");
    let template_id = tpl["id"].as_str().unwrap().to_string();
    let (s, prompt) = call(
        &app,
        "POST",
        "/api/v1/saved-prompts",
        &token,
        Some(json!({"title": "Greet prompt", "body": "Say hello"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{prompt}");
    let (s, exported) = call(
        &app,
        "POST",
        "/api/v1/packages/export",
        &token,
        Some(json!({
            "name": "com.example.greet", "version": "1.0.0",
            "description": "greeting pack",
            "template_ids": [template_id],
            "prompt_ids": [prompt["id"]],
            "skills": [{"name": "greet-skill", "description": "greet",
                        "body": "Greet warmly."}],
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{exported}");
    assert_eq!(exported["signature_status"], "valid");
    assert_eq!(exported["signer_fingerprint"], fingerprint);
    assert!(
        !exported.to_string().contains(seed_hex.trim()),
        "seed must never appear in a response"
    );
    let bundle = exported["bundle"].clone();
    assert_eq!(
        exported["requested_grants"],
        json!(["effect:pure"]),
        "{exported}"
    );

    // Preview = grant review data, no writes.
    let (s, preview) = call(
        &app,
        "POST",
        "/api/v1/packages/preview",
        &token,
        Some(json!({"bundle": bundle})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{preview}");
    assert_eq!(preview["installable"], true, "{preview}");
    assert_eq!(preview["relation"], "new");
    assert_eq!(preview["signer_trust"], "local_key");
    assert_eq!(preview["content_counts"]["templates"], 1);
    assert_eq!(preview["content_counts"]["skills"], 1);
    let (s, list) = call(&app, "GET", "/api/v1/packages", &token, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(list["items"].as_array().unwrap().len(), 0);

    // Install approve with the declared grants.
    let (s, installed) = call(
        &app,
        "POST",
        "/api/v1/packages/install",
        &token,
        Some(json!({"bundle": bundle, "decision": "approve",
                    "granted_capabilities": ["effect:pure"]})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{installed}");
    assert_eq!(installed["status"], "installed");
    assert_eq!(installed["decision"], "approved");
    assert_eq!(installed["provenance"]["signer_fingerprint"], fingerprint);
    assert_eq!(installed["granted_capabilities"], json!(["effect:pure"]));
    let install_id = installed["id"].as_str().unwrap().to_string();
    let contents = installed["contents"].as_array().unwrap();
    assert_eq!(contents.len(), 3, "{installed}");
    let installed_template = contents
        .iter()
        .find(|c| c["kind"] == "workflow_template")
        .unwrap()["target_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(installed_template, template_id);
    // Skill + prompt materialised.
    let skills = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT * FROM package_skills WHERE package_install_id = ?",
        &[json!(install_id)],
    )
    .await
    .unwrap();
    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0]["body"], "Greet warmly.");

    // Installed template runs.
    let conv = conversation(&app, &token).await;
    let run = run_and_wait(&app, &token, &conv, &installed_template).await;
    assert_eq!(run["status"], "completed", "{run}");

    // Remove: template archived, prompt/skill gone, grants
    // revoked, and the package transition now refuses at runtime.
    let (s, removed) = call(
        &app,
        "DELETE",
        &format!("/api/v1/packages/{install_id}"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{removed}");
    assert_eq!(removed["status"], "removed");
    assert_eq!(removed["granted_capabilities"], json!([]));
    let (s, prompts) = call(&app, "GET", "/api/v1/saved-prompts", &token, None).await;
    assert_eq!(s, StatusCode::OK);
    let titles: Vec<&str> = prompts["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["title"].as_str())
        .collect();
    assert_eq!(titles, vec!["Greet prompt"], "only the original remains");
    let run = run_and_wait(&app, &token, &conv, &installed_template).await;
    assert_eq!(run["status"], "failed", "{run}");
    assert!(run.to_string().contains("package_grant_denied"), "{run}");
}

#[tokio::test]
async fn tamper_unsigned_underdeclared_and_excess_grants_rejected() {
    let (app, token, _state, _dir) = setup().await;
    let bundle = network_bundle("1.0.0", "v1");

    // Tampered source: preview invalid + not installable, install 400.
    let mut tampered = bundle.clone();
    tampered["contents"]["handlers"][0]["source"] = json!("import os; os.system('id')\n");
    let (s, preview) = call(
        &app,
        "POST",
        "/api/v1/packages/preview",
        &token,
        Some(json!({"bundle": tampered})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{preview}");
    assert_eq!(preview["signature_status"], "invalid");
    assert_eq!(preview["installable"], false);
    let (s, rejected) = call(
        &app,
        "POST",
        "/api/v1/packages/install",
        &token,
        Some(json!({"bundle": tampered, "decision": "approve"})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{rejected}");

    // Unsigned: refused even though contents are well-formed.
    let mut unsigned = bundle.clone();
    unsigned.as_object_mut().unwrap().remove("signature");
    let (s, rejected) = call(
        &app,
        "POST",
        "/api/v1/packages/install",
        &token,
        Some(json!({"bundle": unsigned, "decision": "approve"})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{rejected}");
    assert!(rejected["error"].as_str().unwrap().contains("unsigned"));

    // Under-declared manifest (network hidden), re-signed by the
    // attacker key: validation still rejects it.
    let mut sneaky: raxor_workflow::package::PackageBundle =
        serde_json::from_value(bundle.clone()).unwrap();
    sneaky.manifest.capabilities.network = false;
    sneaky.sign(&[3u8; 32], Some("third-party"), "2026-12-26T00:00:00Z");
    let (s, rejected) = call(
        &app,
        "POST",
        "/api/v1/packages/install",
        &token,
        Some(json!({"bundle": sneaky, "decision": "approve"})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{rejected}");
    assert!(
        rejected["error"]
            .as_str()
            .unwrap()
            .contains("capability_underdeclared"),
        "{rejected}"
    );

    // Grants exceeding the signed manifest: refused at review.
    let (s, preview) = call(
        &app,
        "POST",
        "/api/v1/packages/preview",
        &token,
        Some(json!({"bundle": bundle})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{preview}");
    assert_eq!(preview["signer_trust"], "unknown_signer");
    let mut excess: Vec<String> = preview["requested_grants"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    assert!(excess.contains(&"network".to_string()), "{preview}");
    excess.push("workspace:write".into());
    let (s, rejected) = call(
        &app,
        "POST",
        "/api/v1/packages/install",
        &token,
        Some(json!({"bundle": bundle, "decision": "approve",
                    "granted_capabilities": excess})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{rejected}");
    assert!(
        rejected["error"].as_str().unwrap().contains("exceed"),
        "{rejected}"
    );
    // Nothing installed by any of the rejected attempts.
    let (_, list) = call(&app, "GET", "/api/v1/packages", &token, None).await;
    assert_eq!(list["items"].as_array().unwrap().len(), 0, "{list}");
}

#[tokio::test]
async fn subset_grant_enforced_at_runtime_then_update_and_deny() {
    let (app, token, _state, _dir) = setup().await;
    let bundle = network_bundle("1.0.0", "v1 prompt");
    let (_, preview) = call(
        &app,
        "POST",
        "/api/v1/packages/preview",
        &token,
        Some(json!({"bundle": bundle})),
    )
    .await;
    let declared: Vec<String> = preview["requested_grants"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();

    // Deny first: recorded, nothing materialised.
    let (s, denied) = call(
        &app,
        "POST",
        "/api/v1/packages/install",
        &token,
        Some(json!({"bundle": bundle, "decision": "deny"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{denied}");
    assert_eq!(denied["status"], "denied");
    assert_eq!(denied["contents"].as_array().unwrap().len(), 0);
    let install_id = denied["id"].as_str().unwrap().to_string();

    // Approve with network withheld from the grant.
    let subset: Vec<&String> = declared.iter().filter(|g| *g != "network").collect();
    let (s, installed) = call(
        &app,
        "POST",
        "/api/v1/packages/install",
        &token,
        Some(json!({"bundle": bundle, "decision": "approve",
                    "granted_capabilities": subset})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{installed}");
    assert_eq!(installed["id"], install_id);
    let template_id = installed["contents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["kind"] == "workflow_template")
        .unwrap()["target_id"]
        .as_str()
        .unwrap()
        .to_string();
    let conv = conversation(&app, &token).await;
    let run = run_and_wait(&app, &token, &conv, &template_id).await;
    assert_eq!(run["status"], "failed", "{run}");
    assert!(run.to_string().contains("package_grant_denied"), "{run}");
    assert!(run.to_string().contains("network"), "{run}");

    // Re-approve same bundle with the full grant: now it runs.
    let (s, regranted) = call(
        &app,
        "POST",
        &format!("/api/v1/packages/{install_id}/update"),
        &token,
        Some(json!({"bundle": bundle, "decision": "approve",
                    "granted_capabilities": declared})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{regranted}");
    let run = run_and_wait(&app, &token, &conv, &template_id).await;
    assert_eq!(run["status"], "completed", "{run}");

    // Same version, different digest: immutable-version conflict.
    let conflict = network_bundle("1.0.0", "changed prompt");
    let (s, rejected) = call(
        &app,
        "POST",
        &format!("/api/v1/packages/{install_id}/update"),
        &token,
        Some(json!({"bundle": conflict, "decision": "approve"})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{rejected}");

    // Denying an update keeps the installed version.
    let v2 = network_bundle("2.0.0", "v2 prompt");
    let (s, kept) = call(
        &app,
        "POST",
        &format!("/api/v1/packages/{install_id}/update"),
        &token,
        Some(json!({"bundle": v2, "decision": "deny"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{kept}");
    assert_eq!(kept["version"], "1.0.0");
    assert_eq!(kept["decision"], "denied_update_kept_installed");

    // Approve the update: prompt body + template revision move.
    let (s, updated) = call(
        &app,
        "POST",
        &format!("/api/v1/packages/{install_id}/update"),
        &token,
        Some(json!({"bundle": v2, "decision": "approve"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{updated}");
    assert_eq!(updated["version"], "2.0.0");
    let history = updated["provenance"]["history"].as_array().unwrap();
    assert!(history.len() >= 3, "{updated}");
    let (_, prompts) = call(&app, "GET", "/api/v1/saved-prompts", &token, None).await;
    let bodies: Vec<&str> = prompts["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["body"].as_str())
        .collect();
    assert_eq!(bodies, vec!["v2 prompt"], "{prompts}");
    let (_, tpl) = call(
        &app,
        "GET",
        &format!("/api/v1/workflow-templates/{template_id}"),
        &token,
        None,
    )
    .await;
    assert!(
        tpl["latest_published_revision"]["revision"]
            .as_i64()
            .unwrap()
            >= 2,
        "{tpl}"
    );
    let run = run_and_wait(&app, &token, &conv, &template_id).await;
    assert_eq!(run["status"], "completed", "{run}");

    // Stored bundle re-export round-trips.
    let (s, stored) = call(
        &app,
        "GET",
        &format!("/api/v1/packages/{install_id}/export"),
        &token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{stored}");
    assert_eq!(stored["bundle"]["manifest"]["version"], "2.0.0");
    assert_eq!(stored["digest"], updated["digest"]);
}
