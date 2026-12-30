//! RSI Wave 2 DSL editor API: POST /workflows/dsl/check (parse +
//! compile + validate + analysis diagnostics with source spans)
//! and /workflows/dsl/decompile (canonical net form, lossy
//! labelled). Server is the single validator (RSI-PLAN §4).
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use raxor_server::{build_state, config::Config, router, AppState};
use serde_json::{json, Value};
use tower::ServiceExt;

async fn setup(enabled: bool) -> (axum::Router, String, AppState) {
    let dir = std::env::temp_dir().join(format!("raxor-wf-dsl-{}", raxor_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = Config {
        database_url: format!(
            "sqlite://{}?mode=rwc",
            dir.join("raxor.db").to_string_lossy()
        ),
        lake_dir: dir.join("lake"),
        admin_api_key: None,
        bootstrap_keys_env: None,
        public_origin: None,
        bind: "127.0.0.1:0".into(),
        fake_agent_bin: std::env::var("RAXOR_FAKE_AGENT_BIN").unwrap_or_else(|_| {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/debug/raxor-fake-agent")
                .to_string_lossy()
                .to_string()
        }),
        acp_tunnel_token: None,
        remote_acp_url: None,
        max_artifact_bytes: 1024 * 1024,
        workflows_enabled: enabled,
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
    (router(state.clone()), token, state)
}

async fn call(
    app: &axum::Router,
    uri: &str,
    token: Option<&str>,
    body: Value,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method("POST").uri(uri);
    if let Some(t) = token {
        req = req.header("authorization", format!("Bearer {t}"));
    }
    let req = req
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 4 << 20)
        .await
        .unwrap();
    let v: Value =
        serde_json::from_slice(&bytes).unwrap_or(json!({"raw": String::from_utf8_lossy(&bytes)}));
    (status, v)
}

const GOOD: &str = "\
workflow greeting {
  param name: string required;
  seq {
    step validate = handler builtin.validate(required_pointers = [\"/params/name\"])
      effects [pure];
    step map = handler builtin.map()
      ensures exists(output.greeting)
      effects [pure];
  }
}
";

#[tokio::test]
async fn dsl_check_compiles_validates_and_returns_spans() {
    let (app, token, _st) = setup(true).await;
    let (status, body) = call(
        &app,
        "/api/v1/workflows/dsl/check",
        Some(&token),
        json!({"source": GOOD}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], json!(true), "{body}");
    assert_eq!(body["name"], json!("greeting"));
    let transitions = body["definition"]["transitions"].as_array().unwrap();
    assert_eq!(transitions.len(), 2);
    assert_eq!(transitions[0]["key"], json!("validate"));
    // Contracts sidecar rides along; ensures is not in the template.
    let contracts = body["contracts"].as_array().unwrap();
    assert!(contracts
        .iter()
        .any(|c| c["transition"] == json!("map") && c["ensures"]["op"] == json!("exists")));
    // Source spans point at the step lines (1-based).
    let spans = body["source_spans"].as_array().unwrap();
    let map_span = spans
        .iter()
        .find(|s| s["transition"] == json!("map"))
        .expect("map span");
    assert_eq!(map_span["line"], json!(6), "{spans:?}");
    assert!(body["analysis"]["summary"]["publishable"] == json!(true));
    assert!(body["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .all(|d| d["severity"] != json!("error")));
}

#[tokio::test]
async fn dsl_check_parse_error_is_one_diagnostic_with_position() {
    let (app, token, _st) = setup(true).await;
    let (status, body) = call(
        &app,
        "/api/v1/workflows/dsl/check",
        Some(&token),
        json!({"source": "workflow broken {\n  seq {\n    step a = handler builtin.map(;\n  }\n}\n"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], json!(false));
    assert!(body["definition"].is_null());
    let diags = body["diagnostics"].as_array().unwrap();
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0]["severity"], json!("error"));
    assert_eq!(diags[0]["code"], json!("dsl"));
    assert!(diags[0]["line"].as_u64().unwrap() >= 3);
    assert!(diags[0]["col"].as_u64().unwrap() >= 1);
}

#[tokio::test]
async fn dsl_check_unknown_handler_maps_to_step_span() {
    let (app, token, _st) = setup(true).await;
    let src = "\
workflow demo {
  seq {
    step first = handler builtin.map() effects [pure];
    step second = handler ai.raxor.nip.nope() effects [pure];
  }
}
";
    let (status, body) = call(
        &app,
        "/api/v1/workflows/dsl/check",
        Some(&token),
        json!({"source": src}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], json!(false), "{body}");
    // Definition still returned for diagram preview.
    assert_eq!(
        body["definition"]["transitions"].as_array().unwrap().len(),
        2
    );
    let diag = body["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["transitions"] == json!(["second"]) && d["severity"] == json!("error"))
        .expect("diagnostic naming second");
    assert_eq!(diag["line"], json!(4), "{diag}");
    assert_eq!(diag["severity"], json!("error"));
    // Validation error + analysis warning for the same unknown
    // handler dedupe to the single error diagnostic.
    assert_eq!(
        body["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|d| d["code"] == json!("unknown_handler"))
            .count(),
        1,
        "{body}"
    );
}

#[tokio::test]
async fn dsl_check_analysis_findings_become_diagnostics() {
    let (app, token, _st) = setup(true).await;
    // Deadlocked net in explicit form (join needs a+b, b consumes a).
    let src = "\
workflow deadlock {
  net {
    place start start;
    place a;
    place b;
    place done end;
    transition make_a = handler builtin.map();
    transition make_b = handler builtin.map();
    transition join = handler builtin.join();
    arc start -> make_a;
    arc make_a -> a;
    arc a -> make_b;
    arc make_b -> b;
    arc a -> join;
    arc b -> join;
    arc join -> done;
  }
}
";
    let (status, body) = call(
        &app,
        "/api/v1/workflows/dsl/check",
        Some(&token),
        json!({"source": src}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], json!(false), "{body}");
    let diag = body["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["code"] == json!("deadlock"))
        .expect("deadlock diagnostic");
    assert_eq!(diag["severity"], json!("error"));
    // Mapped to a transition span, not the 1:1 fallback.
    assert!(diag["line"].as_u64().unwrap() > 1, "{diag}");
}

#[tokio::test]
async fn dsl_decompile_round_trips_and_labels_lossy() {
    let (app, token, _st) = setup(true).await;
    let definition = json!({
        "schema_version": "raxor.workflow-template.v1",
        "params": [{"name": "name", "type": "string", "required": true}],
        "places": [
            {"key": "start", "is_start": true},
            {"key": "done", "is_end": true}
        ],
        "transitions": [{
            "key": "map", "handler_key": "builtin.map",
            "resources": {"memory_limit_bytes": 1048576}
        }],
        "arcs": [
            {"from": "start", "to": "map"},
            {"from": "map", "to": "done"}
        ]
    });
    let (status, body) = call(
        &app,
        "/api/v1/workflows/dsl/decompile",
        Some(&token),
        json!({"name": "My Workflow!", "definition": definition}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let source = body["source"].as_str().unwrap();
    assert!(source.contains("workflow My_Workflow_ {"), "{source}");
    assert!(
        source.contains("transition map = handler builtin.map"),
        "{source}"
    );
    assert!(source.contains("unrepresentable in DSL v1"), "{source}");
    let lossy = body["lossy"].as_array().unwrap();
    assert_eq!(lossy.len(), 2, "{lossy:?}"); // name + resources

    // The decompiled text checks clean (resources comment aside).
    let (status, checked) = call(
        &app,
        "/api/v1/workflows/dsl/check",
        Some(&token),
        json!({"source": source}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{checked}");
    assert_eq!(checked["ok"], json!(true), "{checked}");
    assert_eq!(checked["name"], json!("My_Workflow_"));
}

#[tokio::test]
async fn dsl_endpoints_are_gated_and_authenticated() {
    let (app, _token, _st) = setup(true).await;
    let (status, _) = call(
        &app,
        "/api/v1/workflows/dsl/check",
        None,
        json!({"source": GOOD}),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (app, token, _st) = setup(false).await;
    let (status, _) = call(
        &app,
        "/api/v1/workflows/dsl/check",
        Some(&token),
        json!({"source": GOOD}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &app,
        "/api/v1/workflows/dsl/decompile",
        Some(&token),
        json!({"name": "x", "definition": {}}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn dsl_endpoints_in_openapi() {
    let doc = raxor_server::openapi::document();
    for path in [
        "/api/v1/workflows/dsl/check",
        "/api/v1/workflows/dsl/decompile",
    ] {
        let entry = &doc["paths"][path];
        assert!(entry["post"]["summary"].is_string(), "{path}: {entry}");
        assert!(entry.get("get").is_none(), "{path} is POST-only");
    }
}
