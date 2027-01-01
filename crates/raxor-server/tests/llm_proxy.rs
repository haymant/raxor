//! OpenAI-compatible LLM proxy (`--proxy` gateway `/v1/*`,
//! docs/ACP-PROXY.md): stub OpenAI upstream(s) + real RAXOR
//! router/auth. One sequential test: proxy config is env
//! (`RAXOR_ACP_PROXY`, `RAXOR_LLM_PROXY_*`), read per
//! request, so cases toggle env in order.
use axum::{
    body::{Body, Bytes},
    extract::{OriginalUri, Path, State},
    http::{HeaderMap, Request, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use raxor_server::{build_state, config::Config, router};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

#[derive(Default, Clone)]
struct Recorded {
    auth: Vec<Option<String>>,
    paths: Vec<String>,
    bodies: Vec<String>,
    content_types: Vec<Option<String>>,
}

type Shared = Arc<Mutex<Recorded>>;

fn record(shared: &Shared, path: &str, headers: &HeaderMap, body: &[u8]) {
    let mut rec = shared.lock().unwrap();
    rec.auth.push(
        headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string),
    );
    rec.paths.push(path.to_string());
    rec.bodies.push(String::from_utf8_lossy(body).into_owned());
    rec.content_types.push(
        headers
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string),
    );
}

async fn stub_models(
    State(shared): State<Shared>,
    uri: OriginalUri,
    headers: HeaderMap,
) -> Response {
    let q = uri.query().unwrap_or_default().to_string();
    record(&shared, &format!("/v1/models?{q}"), &headers, b"");
    // Unsloth-like: default = text only; modality filter
    // surfaces hidden media/embedding models.
    let data = match q.as_str() {
        "output_modalities=image" => {
            json!([{"id": "Qwen-Image-2.1-Turbo-GGUF", "object": "model", "loaded": false}])
        }
        "output_modalities=audio" => {
            json!([{"id": "Kokoro-82M", "object": "model", "loaded": true}])
        }
        "output_modalities=video" => {
            json!([{"id": "Wan2.2-TI2V-5B-GGUF", "object": "model", "loaded": false}])
        }
        "output_modalities=embedding" => {
            json!([{"id": "Qwen3-Embedding-0.6B", "object": "model", "loaded": true}])
        }
        "output_modalities=decisions" => json!([]),
        _ => json!([
            {"id": "unsloth/Qwen4-35B-A3B-GGUF", "object": "model", "loaded": true},
            {"id": "whisper-large-v3-turbo", "object": "model"},
        ]),
    };
    Json(json!({"object": "list", "data": data})).into_response()
}

async fn stub_model_detail(
    State(shared): State<Shared>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    record(&shared, &format!("/v1/models/{id}"), &headers, b"");
    Json(json!({"id": id, "object": "model", "loaded": true})).into_response()
}

async fn stub_audio_generate(
    State(shared): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    record(&shared, "/v1/audio/generate", &headers, &body);
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "audio/wav")
        .body(Body::from(b"RIFFstub".to_vec()))
        .unwrap()
}

async fn stub_videos(State(shared): State<Shared>, headers: HeaderMap, body: Bytes) -> Response {
    record(&shared, "/v1/videos", &headers, &body);
    Json(json!({"id": "vid-123", "object": "video", "status": "queued"})).into_response()
}

async fn stub_video_detail(
    State(shared): State<Shared>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    record(&shared, &format!("/v1/videos/{id}"), &headers, b"");
    Json(json!({"id": id, "object": "video", "status": "completed"})).into_response()
}

async fn stub_video_content(
    State(shared): State<Shared>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    record(&shared, &format!("/v1/videos/{id}/content"), &headers, b"");
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "video/mp4")
        .body(Body::from(vec![0, 0, 0, 24, b'f', b't', b'y', b'p']))
        .unwrap()
}

async fn stub_video_delete(
    State(shared): State<Shared>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    record(&shared, &format!("DELETE /v1/videos/{id}"), &headers, b"");
    Json(json!({"id": id, "deleted": true})).into_response()
}

async fn stub_chat(State(shared): State<Shared>, headers: HeaderMap, body: Bytes) -> Response {
    record(&shared, "/v1/chat/completions", &headers, &body);
    let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    if v["stream"] == json!(true) {
        return Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "text/event-stream")
            .header("x-stub-header", "streamed")
            .body(Body::from(
                "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n\ndata: [DONE]\n\n",
            ))
            .unwrap();
    }
    Json(json!({
        "id": "chatcmpl-stub", "object": "chat.completion",
        "model": v["model"],
        "choices": [{"message": {"role": "assistant", "content": "hello from stub"},
                     "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 3, "completion_tokens": 4},
    }))
    .into_response()
}

async fn stub_embeddings(
    State(shared): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    record(&shared, "/v1/embeddings", &headers, &body);
    Json(
        json!({"object": "list", "data": [{"object": "embedding", "index": 0,
        "embedding": [0.1, 0.2, 0.3]}], "model": "stub-embed"}),
    )
    .into_response()
}

async fn stub_speech(State(shared): State<Shared>, headers: HeaderMap, body: Bytes) -> Response {
    record(&shared, "/v1/audio/speech", &headers, &body);
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "audio/mpeg")
        .body(Body::from(vec![0xff, 0xfb, 0x90, 0x00, 1, 2, 3]))
        .unwrap()
}

async fn stub_transcriptions(
    State(shared): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    record(&shared, "/v1/audio/transcriptions", &headers, &body);
    Json(json!({"text": "transcribed stub audio"})).into_response()
}

async fn stub_images(State(shared): State<Shared>, headers: HeaderMap, body: Bytes) -> Response {
    record(&shared, "/v1/images/generations", &headers, &body);
    Json(json!({"created": 1, "data": [{"b64_json": "iVBORw0KGgo="}]})).into_response()
}

async fn spawn_stub() -> (String, Shared) {
    let shared: Shared = Arc::new(Mutex::new(Recorded::default()));
    let app = Router::new()
        .route("/v1/models", get(stub_models))
        .route("/v1/models/{*id}", get(stub_model_detail))
        .route("/v1/audio/generate", post(stub_audio_generate))
        .route("/v1/videos", post(stub_videos))
        .route(
            "/v1/videos/{id}",
            get(stub_video_detail).delete(stub_video_delete),
        )
        .route("/v1/videos/{id}/content", get(stub_video_content))
        .route("/v1/chat/completions", post(stub_chat))
        .route("/v1/embeddings", post(stub_embeddings))
        .route("/v1/audio/speech", post(stub_speech))
        .route("/v1/audio/transcriptions", post(stub_transcriptions))
        .route("/v1/images/generations", post(stub_images))
        .with_state(shared.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), shared)
}

async fn setup() -> (Router, String) {
    let dir = std::env::temp_dir().join(format!("raxor-llm-proxy-{}", raxor_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = Config {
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
    };
    let state = build_state(cfg).await.unwrap();
    let token = std::fs::read_to_string(dir.join("lake/bootstrap-api-key.txt"))
        .unwrap()
        .trim()
        .to_string();
    (router(state), token)
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    bytes: Bytes,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.bytes)
            .unwrap_or_else(|_| json!({"raw": String::from_utf8_lossy(&self.bytes)}))
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }
}

async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    content_type: Option<&str>,
    body: Vec<u8>,
) -> Reply {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        req = req.header("authorization", format!("Bearer {token}"));
    }
    if let Some(ct) = content_type {
        req = req.header("content-type", ct);
    }
    let res = app
        .clone()
        .oneshot(req.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = axum::body::to_bytes(res.into_body(), 8 << 20)
        .await
        .unwrap();
    Reply {
        status,
        headers,
        bytes,
    }
}

fn clear_proxy_env() {
    for var in [
        "RAXOR_ACP_PROXY",
        "RAXOR_LLM_PROXY_URL",
        "RAXOR_LLM_PROXY_ROUTES",
        "RAXOR_LLM_PROXY_KEY",
        "RAXOR_LLM_PROXY_KEY_OLLAMA",
        "RAXOR_LLM_PROXY_MAX_BODY_BYTES",
    ] {
        std::env::remove_var(var);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn llm_proxy_endpoints_auth_routing_and_failures() {
    clear_proxy_env();
    let (app, token) = setup().await;
    let (stub, shared) = spawn_stub().await;
    let (ollama_stub, ollama_shared) = spawn_stub().await;
    let chat_body = json!({"model": "unsloth/Qwen4-35B-A3B-GGUF",
        "messages": [{"role": "user", "content": "hi"}]})
    .to_string()
    .into_bytes();

    // Proxy off: authenticated /v1/* is 404, stub untouched.
    let r = call(&app, "GET", "/v1/models", Some(&token), None, vec![]).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    assert_eq!(r.json()["error"]["code"], json!("llm_proxy_disabled"));
    let r = call(
        &app,
        "POST",
        "/v1/chat/completions",
        Some(&token),
        Some("application/json"),
        chat_body.clone(),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    assert!(shared.lock().unwrap().paths.is_empty());

    // Proxy on, default + named upstream, upstream keys set.
    std::env::set_var("RAXOR_ACP_PROXY", "1");
    std::env::set_var("RAXOR_LLM_PROXY_URL", &stub);
    std::env::set_var("RAXOR_LLM_PROXY_ROUTES", format!("ollama={ollama_stub}/v1"));
    std::env::set_var("RAXOR_LLM_PROXY_KEY", "local-upstream-key");
    std::env::set_var("RAXOR_LLM_PROXY_KEY_OLLAMA", "ollama-upstream-key");

    // No auth / bad auth: 401 before any upstream call.
    let r = call(&app, "GET", "/v1/models", None, None, vec![]).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.text());
    let r = call(
        &app,
        "POST",
        "/v1/chat/completions",
        Some("not-a-key"),
        Some("application/json"),
        chat_body.clone(),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.text());
    assert!(shared.lock().unwrap().paths.is_empty());

    // Models aggregated: default ids raw, named ids prefixed.
    let r = call(&app, "GET", "/v1/models", Some(&token), None, vec![]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let ids: Vec<String> = r.json()["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap().to_string())
        .collect();
    assert!(
        ids.contains(&"unsloth/Qwen4-35B-A3B-GGUF".to_string()),
        "{ids:?}"
    );
    assert!(
        ids.contains(&"ollama/unsloth/Qwen4-35B-A3B-GGUF".to_string()),
        "{ids:?}"
    );
    // Discovery merged hidden modalities, deduped, annotated.
    for (id, modality) in [
        ("Qwen-Image-2.1-Turbo-GGUF", "image"),
        ("Kokoro-82M", "audio"),
        ("Wan2.2-TI2V-5B-GGUF", "video"),
        ("Qwen3-Embedding-0.6B", "embedding"),
        ("ollama/Wan2.2-TI2V-5B-GGUF", "video"),
    ] {
        assert!(ids.contains(&id.to_string()), "{id} missing in {ids:?}");
        let item = r.json()["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == json!(id))
            .unwrap()
            .clone();
        assert!(
            item["raxor_output_modalities"]
                .as_array()
                .unwrap()
                .contains(&json!(modality)),
            "{id}: {item}"
        );
    }
    assert_eq!(
        ids.iter()
            .filter(|i| *i == "unsloth/Qwen4-35B-A3B-GGUF")
            .count(),
        1,
        "deduped: {ids:?}"
    );
    // Explicit modality filter passes through.
    let r = call(
        &app,
        "GET",
        "/v1/models?output_modalities=video",
        Some(&token),
        None,
        vec![],
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let vids: Vec<String> = r.json()["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        vids,
        vec!["Wan2.2-TI2V-5B-GGUF", "ollama/Wan2.2-TI2V-5B-GGUF"]
    );
    // Model detail: URL-encoded slashy id + named route strip.
    let r = call(
        &app,
        "GET",
        "/v1/models/unsloth%2FQwen4-35B-A3B-GGUF",
        Some(&token),
        None,
        vec![],
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["id"], json!("unsloth/Qwen4-35B-A3B-GGUF"));
    let r = call(
        &app,
        "GET",
        "/v1/models/ollama%2Fllama3",
        Some(&token),
        None,
        vec![],
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["id"], json!("llama3"));
    // Upstream saw the local key, never the RAXOR key.
    {
        let rec = shared.lock().unwrap();
        assert_eq!(rec.auth.len(), 8, "6 discovery + filter + detail");
        assert!(rec
            .auth
            .iter()
            .all(|a| a.as_deref() == Some("Bearer local-upstream-key")));
        let rec = ollama_shared.lock().unwrap();
        assert_eq!(rec.auth.len(), 8);
        assert!(rec
            .auth
            .iter()
            .all(|a| a.as_deref() == Some("Bearer ollama-upstream-key")));
    }

    // Chat non-stream: slashy model stays on default upstream.
    let r = call(
        &app,
        "POST",
        "/v1/chat/completions",
        Some(&token),
        Some("application/json"),
        chat_body.clone(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(
        r.json()["choices"][0]["message"]["content"],
        json!("hello from stub")
    );

    // Chat stream: SSE chunks + content-type + custom header.
    let stream_body = json!({"model": "unsloth/Qwen4-35B-A3B-GGUF", "stream": true,
        "messages": [{"role": "user", "content": "hi"}]})
    .to_string()
    .into_bytes();
    let r = call(
        &app,
        "POST",
        "/v1/chat/completions",
        Some(&token),
        Some("application/json"),
        stream_body,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(
        r.text().contains("Hel") && r.text().contains("[DONE]"),
        "{}",
        r.text()
    );
    assert_eq!(r.headers.get("content-type").unwrap(), "text/event-stream");
    assert_eq!(r.headers.get("x-stub-header").unwrap(), "streamed");

    // Named route: prefix stripped before upstream.
    let named_body = json!({"model": "ollama/llama3",
        "messages": [{"role": "user", "content": "hi"}]})
    .to_string()
    .into_bytes();
    let r = call(
        &app,
        "POST",
        "/v1/chat/completions",
        Some(&token),
        Some("application/json"),
        named_body,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["model"], json!("llama3"));
    assert!(
        ollama_shared
            .lock()
            .unwrap()
            .bodies
            .iter()
            .any(|b| b.contains("\"model\":\"llama3\"")),
        "prefix not stripped"
    );

    // Embeddings + images JSON passthrough.
    let r = call(
        &app,
        "POST",
        "/v1/embeddings",
        Some(&token),
        Some("application/json"),
        json!({"model": "stub-embed", "input": "hello"})
            .to_string()
            .into_bytes(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["data"][0]["embedding"][1], json!(0.2));
    let r = call(
        &app,
        "POST",
        "/v1/images/generations",
        Some(&token),
        Some("application/json"),
        json!({"model": "stub-image", "prompt": "a cat"})
            .to_string()
            .into_bytes(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["data"][0]["b64_json"], json!("iVBORw0KGgo="));

    // Speech: binary audio bytes + content-type preserved.
    let r = call(
        &app,
        "POST",
        "/v1/audio/speech",
        Some(&token),
        Some("application/json"),
        json!({"model": "stub-tts", "input": "hello", "voice": "alloy"})
            .to_string()
            .into_bytes(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.headers.get("content-type").unwrap(), "audio/mpeg");
    assert_eq!(&r.bytes[..], &[0xff, 0xfb, 0x90, 0x00, 1, 2, 3]);

    // Transcriptions: multipart passthrough, boundary kept,
    // named-route model prefix stripped in the form field.
    let multipart = concat!(
        "--BOUNDARY\r\n",
        "Content-Disposition: form-data; name=\"model\"\r\n\r\n",
        "ollama/whisper-1\r\n",
        "--BOUNDARY\r\n",
        "Content-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\n",
        "Content-Type: audio/wav\r\n\r\n",
        "RIFFstubdata\r\n",
        "--BOUNDARY--\r\n",
    )
    .as_bytes()
    .to_vec();
    let r = call(
        &app,
        "POST",
        "/v1/audio/transcriptions",
        Some(&token),
        Some("multipart/form-data; boundary=BOUNDARY"),
        multipart,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["text"], json!("transcribed stub audio"));
    {
        let rec = ollama_shared.lock().unwrap();
        let idx = rec
            .paths
            .iter()
            .position(|p| p == "/v1/audio/transcriptions")
            .expect("transcription reached named upstream");
        assert!(
            rec.bodies[idx].contains("\r\n\r\nwhisper-1\r\n"),
            "{}",
            rec.bodies[idx]
        );
        assert!(rec.bodies[idx].contains("RIFFstubdata"));
        assert_eq!(
            rec.content_types[idx].as_deref(),
            Some("multipart/form-data; boundary=BOUNDARY")
        );
    }

    // Audio generate binary + video async create/poll/content/delete.
    let r = call(
        &app,
        "POST",
        "/v1/audio/generate",
        Some(&token),
        Some("application/json"),
        json!({"model": "default", "input": "hello"})
            .to_string()
            .into_bytes(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.headers.get("content-type").unwrap(), "audio/wav");
    let r = call(
        &app,
        "POST",
        "/v1/videos",
        Some(&token),
        Some("application/json"),
        json!({"model": "default", "prompt": "b-roll"})
            .to_string()
            .into_bytes(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["id"], json!("vid-123"));
    let r = call(
        &app,
        "GET",
        "/v1/videos/vid-123",
        Some(&token),
        None,
        vec![],
    )
    .await;
    assert_eq!(r.json()["status"], json!("completed"), "{}", r.text());
    let r = call(
        &app,
        "GET",
        "/v1/videos/vid-123/content",
        Some(&token),
        None,
        vec![],
    )
    .await;
    assert_eq!(r.headers.get("content-type").unwrap(), "video/mp4");
    assert_eq!(&r.bytes[4..], b"ftyp");
    let r = call(
        &app,
        "DELETE",
        "/v1/videos/vid-123",
        Some(&token),
        None,
        vec![],
    )
    .await;
    assert_eq!(r.json()["deleted"], json!(true), "{}", r.text());
    // Unknown /v1 route is not proxied (allowlist).
    let r = call(&app, "GET", "/v1/unknown-thing", Some(&token), None, vec![]).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());

    // Body cap: lowered env cap rejects with 413.
    std::env::set_var("RAXOR_LLM_PROXY_MAX_BODY_BYTES", "16");
    let r = call(
        &app,
        "POST",
        "/v1/chat/completions",
        Some(&token),
        Some("application/json"),
        chat_body.clone(),
    )
    .await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE, "{}", r.text());
    std::env::remove_var("RAXOR_LLM_PROXY_MAX_BODY_BYTES");

    // Upstream down: honest 502 JSON, no fake success.
    std::env::set_var("RAXOR_LLM_PROXY_URL", "http://127.0.0.1:9");
    std::env::remove_var("RAXOR_LLM_PROXY_ROUTES");
    let r = call(
        &app,
        "POST",
        "/v1/chat/completions",
        Some(&token),
        Some("application/json"),
        chat_body,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_GATEWAY, "{}", r.text());
    assert_eq!(r.json()["error"]["code"], json!("llm_proxy_upstream_down"));
    let r = call(&app, "GET", "/v1/models", Some(&token), None, vec![]).await;
    assert_eq!(r.status, StatusCode::BAD_GATEWAY, "{}", r.text());

    clear_proxy_env();
}
