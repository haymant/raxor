//! Wave A LLM tool loop: scripted fake OpenAI-compatible provider
//! (streamed tool-call fragments + a non-streamed variant) and a
//! fake stdio MCP server. Covers read->answer, edit approval
//! denied/approved/always-allow grant reuse, bash + timeout,
//! grep/glob, containment escape denied, MCP namespacing +
//! conservative approval + secret-ref env, iteration cap,
//! compaction labelling, per-turn usage, persisted tool parts,
//! and the workflow agent_task leg (incl. workflow approval gate).
use axum::{
    body::Body,
    extract::State,
    http::{Request, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use raxor_server::{build_state, config::Config, router, AppState};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

// ---------- fake provider ----------

#[derive(Default, Clone)]
struct Recorded {
    chat_bodies: Vec<Value>,
}
type Shared = Arc<Mutex<Recorded>>;

fn sse(payload: String) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/event-stream")
        .body(Body::from(payload))
        .unwrap()
}

fn usage_chunk(model: &str, prompt: u64, completion: u64) -> Value {
    json!({"model": model, "choices": [], "usage": {
        "prompt_tokens": prompt, "completion_tokens": completion,
        "prompt_tokens_details": {"cached_tokens": 1}}})
}

fn text_reply(model: &str, text: &str, prompt: u64, completion: u64) -> Response {
    sse(format!(
        "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        json!({"model": model, "choices": [{"delta": {"content": text}}]}),
        json!({"model": model, "choices": [{"delta": {}, "finish_reason": "stop"}]}),
        usage_chunk(model, prompt, completion),
    ))
}

/// Streamed tool calls in OpenAI fragment shape: id+name first,
/// argument fragments split across chunks.
fn tool_reply(model: &str, calls: &[(&str, &str, Value)], prompt: u64) -> Response {
    let mut frames = String::new();
    for (index, (id, name, args)) in calls.iter().enumerate() {
        let args_text = args.to_string();
        let split = args_text.len() / 2;
        frames.push_str(&format!(
            "data: {}\n\n",
            json!({"model": model, "choices": [{"delta": {"tool_calls": [
                {"index": index, "id": id, "type": "function",
                 "function": {"name": name, "arguments": &args_text[..split]}}]}}]})
        ));
        frames.push_str(&format!(
            "data: {}\n\n",
            json!({"model": model, "choices": [{"delta": {"tool_calls": [
                {"index": index,
                 "function": {"arguments": &args_text[split..]}}]}}]})
        ));
    }
    frames.push_str(&format!(
        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        json!({"model": model, "choices": [{"delta": {}, "finish_reason": "tool_calls"}]}),
        usage_chunk(model, prompt, 5),
    ));
    sse(frames)
}

fn finish_reply(model: &str, text: &str, reason: &str) -> Response {
    sse(format!(
        "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        json!({"model": model, "choices": [{"delta": {"content": text}}]}),
        json!({"model": model, "choices": [{"delta": {}, "finish_reason": reason}]}),
        usage_chunk(model, 6780, 5),
    ))
}

fn tool_results(body: &Value) -> Vec<String> {
    body["messages"]
        .as_array()
        .map(|msgs| {
            msgs.iter()
                .filter(|m| m["role"] == "tool")
                .filter_map(|m| m["content"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// oMLX chat-template rule (LI 2026-12-27): a request whose
/// messages contain no usable user query is rejected with HTTP
/// 400 "Chat template rendering failed: No user query found in
/// messages". Compaction that summarizes the sole user turn into
/// a system summary and retains an assistant/tool tail produces
/// exactly that shape unless RAXOR inserts a synthetic continue
/// user turn — so the fake provider enforces the rule on every
/// request, summarizer calls included.
fn body_has_user_query(body: &Value) -> bool {
    body["messages"].as_array().is_some_and(|msgs| {
        msgs.iter().any(|m| {
            m["role"] == "user" && m["content"].as_str().is_some_and(|t| !t.trim().is_empty())
        })
    })
}

async fn fake_chat(State(shared): State<Shared>, Json(body): Json<Value>) -> Response {
    shared.lock().unwrap().chat_bodies.push(body.clone());
    if !body_has_user_query(&body) {
        return Response::builder()
            .status(StatusCode::BAD_REQUEST)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"error": {"message":
                    "Chat template rendering failed: No user query found in messages"}})
                .to_string(),
            ))
            .unwrap();
    }
    let model = body["model"].as_str().unwrap_or("").to_string();
    let results = tool_results(&body);
    let turn = results.len() as u64;
    match model.as_str() {
        "read-model" => {
            if results.is_empty() {
                tool_reply(
                    &model,
                    &[("call_read", "read", json!({"path": "notes.txt"}))],
                    10,
                )
            } else {
                text_reply(&model, "read done", 20, 6)
            }
        }
        "edit-model" => {
            if results.is_empty() {
                let user = body["messages"]
                    .as_array()
                    .and_then(|m| m.last())
                    .and_then(|m| m["content"].as_str())
                    .unwrap_or("")
                    .to_string();
                let (old, new) = if user.contains("revert") {
                    ("goodbye", "hello")
                } else {
                    ("hello", "goodbye")
                };
                tool_reply(
                    &model,
                    &[(
                        "call_edit",
                        "edit",
                        json!({"path": "notes.txt", "old_text": old, "new_text": new}),
                    )],
                    10,
                )
            } else if results[0].contains("denied") {
                text_reply(&model, "edit denied noted", 20, 6)
            } else {
                text_reply(&model, "edit done", 20, 6)
            }
        }
        "write-two-model" => {
            let user = body["messages"]
                .as_array()
                .and_then(|m| m.iter().rev().find(|m| m["role"] == "user"))
                .and_then(|m| m["content"].as_str())
                .unwrap_or("")
                .to_string();
            if user.contains("patch notes") {
                if results.is_empty() {
                    tool_reply(
                        &model,
                        &[(
                            "call_patch",
                            "patch",
                            json!({"patch": "--- a/notes.txt\n+++ b/notes.txt\n@@ -1,2 +1,2 @@\n-hello needle\n+patched needle\n second line\n"}),
                        )],
                        10,
                    )
                } else {
                    text_reply(&model, "patch done", 20, 6)
                }
            } else if user.contains("third") {
                if results.is_empty() {
                    tool_reply(
                        &model,
                        &[(
                            "call_write3",
                            "write",
                            json!({"path": "third.txt", "content": "third\n"}),
                        )],
                        10,
                    )
                } else {
                    text_reply(&model, "third write done", 20, 6)
                }
            } else if results.is_empty() {
                tool_reply(
                    &model,
                    &[(
                        "call_write1",
                        "write",
                        json!({"path": "first.txt", "content": "first\n"}),
                    )],
                    10,
                )
            } else if results.len() == 1 {
                tool_reply(
                    &model,
                    &[(
                        "call_write2",
                        "write",
                        json!({"path": "sub/second.txt", "content": "second\n"}),
                    )],
                    10,
                )
            } else {
                text_reply(&model, "two writes done", 20, 6)
            }
        }
        "scoped-write-model" => {
            let user = body["messages"]
                .as_array()
                .and_then(|m| m.iter().rev().find(|m| m["role"] == "user"))
                .and_then(|m| m["content"].as_str())
                .unwrap_or("")
                .to_string();
            if results.is_empty() {
                let path = user
                    .split("write-path:")
                    .nth(1)
                    .map(|p| p.trim().to_string())
                    .unwrap_or_else(|| "scoped.txt".into());
                tool_reply(
                    &model,
                    &[(
                        "call_scoped_write",
                        "write",
                        json!({"path": path, "content": "scoped\n"}),
                    )],
                    10,
                )
            } else if results[0].contains("denied") {
                text_reply(&model, "scoped write denied", 20, 6)
            } else {
                text_reply(&model, "scoped write done", 20, 6)
            }
        }
        "scoped-bash-model" => {
            let user = body["messages"]
                .as_array()
                .and_then(|m| m.iter().rev().find(|m| m["role"] == "user"))
                .and_then(|m| m["content"].as_str())
                .unwrap_or("")
                .to_string();
            if results.is_empty() {
                let command = user
                    .split("bash-cmd:")
                    .nth(1)
                    .map(|c| c.trim().to_string())
                    .unwrap_or_else(|| "echo scoped".into());
                tool_reply(
                    &model,
                    &[("call_scoped_bash", "bash", json!({"command": command}))],
                    10,
                )
            } else if results[0].contains("denied") {
                text_reply(&model, "scoped bash denied", 20, 6)
            } else {
                text_reply(&model, "scoped bash done", 20, 6)
            }
        }
        "bash-model" => {
            if results.is_empty() {
                tool_reply(
                    &model,
                    &[(
                        "call_bash",
                        "bash",
                        json!({"command": "echo raxor-bash-ok && pwd"}),
                    )],
                    10,
                )
            } else {
                text_reply(&model, "bash done", 20, 6)
            }
        }
        "sleep-model" => {
            if results.is_empty() {
                tool_reply(
                    &model,
                    &[("call_sleep", "bash", json!({"command": "sleep 5"}))],
                    10,
                )
            } else if results[0].contains("timed out") {
                text_reply(&model, "bash timed out noted", 20, 6)
            } else {
                text_reply(&model, "bash finished", 20, 6)
            }
        }
        "search-model" => {
            if results.is_empty() {
                tool_reply(
                    &model,
                    &[
                        ("call_grep", "grep", json!({"pattern": "needle"})),
                        ("call_glob", "glob", json!({"pattern": "**/*.txt"})),
                    ],
                    10,
                )
            } else {
                text_reply(&model, "search done", 20, 6)
            }
        }
        "escape-model" => {
            if results.is_empty() {
                tool_reply(
                    &model,
                    &[
                        ("call_esc_read", "read", json!({"path": "../secret.txt"})),
                        (
                            "call_esc_write",
                            "write",
                            json!({"path": "../evil.txt", "content": "pwned"}),
                        ),
                    ],
                    10,
                )
            } else {
                text_reply(&model, "escape blocked noted", 20, 6)
            }
        }
        "loop-model" => tool_reply(
            &model,
            &[("call_loop", "read", json!({"path": "notes.txt"}))],
            10 + turn,
        ),
        "compact-model" => {
            if results.len() < 3 {
                tool_reply(
                    &model,
                    &[(
                        "call_big",
                        "read",
                        json!({"path": "big.txt", "limit": 5000}),
                    )],
                    10 + turn,
                )
            } else {
                text_reply(&model, "compact done", 20, 6)
            }
        }
        "mcp-model" => {
            if results.is_empty() {
                tool_reply(
                    &model,
                    &[
                        ("call_ping", "mcp__fake__ping", json!({})),
                        ("call_echo", "mcp__fake__echo", json!({"text": "hi"})),
                    ],
                    10,
                )
            } else {
                text_reply(&model, "mcp done", 20, 6)
            }
        }
        "nonstream-model" => {
            if results.is_empty() {
                Json(json!({
                    "model": model,
                    "choices": [{"message": {"role": "assistant", "content": null,
                        "tool_calls": [{"id": "call_ns", "type": "function",
                            "function": {"name": "read",
                                         "arguments": {"path": "notes.txt"}}}]},
                        "finish_reason": "tool_calls"}],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 5},
                }))
                .into_response()
            } else {
                Json(json!({
                    "model": model,
                    "choices": [{"message": {"role": "assistant",
                        "content": "nonstream done"}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 20, "completion_tokens": 6},
                }))
                .into_response()
            }
        }
        "long-model" => {
            if results.len() < 30 {
                tool_reply(
                    &model,
                    &[(
                        "call_long",
                        "read",
                        json!({"path": "notes.txt", "limit": turn + 1}),
                    )],
                    10 + turn,
                )
            } else {
                text_reply(&model, "long done", 20, 6)
            }
        }
        "flaky-model" => {
            let seen = shared
                .lock()
                .unwrap()
                .chat_bodies
                .iter()
                .filter(|b| b["model"] == "flaky-model")
                .count();
            if seen <= 1 {
                Response::builder()
                    .status(StatusCode::SERVICE_UNAVAILABLE)
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({"error": {"message": "overloaded 503"}}).to_string(),
                    ))
                    .unwrap()
            } else {
                text_reply(&model, "flaky recovered", 10, 5)
            }
        }
        "loopdetect-model" => tool_reply(
            &model,
            &[("call_ld", "read", json!({"path": "notes.txt"}))],
            10 + turn,
        ),
        "slow-model" => {
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            text_reply(&model, "slow done", 10, 5)
        }
        "prefill-model" => {
            // Slow KV prefill: headers/token delayed, then fine.
            tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
            text_reply(&model, "prefill done", 10, 5)
        }
        "stall-model" => {
            // Stalls at large context; succeeds once RAXOR retries
            // with a compacted (reduced) context.
            if body.to_string().contains("[raxor compaction") {
                text_reply(&model, "stall recovered", 10, 5)
            } else {
                tokio::time::sleep(std::time::Duration::from_secs(4)).await;
                text_reply(&model, "stall late", 10, 5)
            }
        }
        "summary-model" | "badsummary-model" => {
            let is_summarizer = body["messages"]
                .as_array()
                .and_then(|m| m.first())
                .and_then(|m| m["content"].as_str())
                .is_some_and(|t| t.contains("structured context-compaction"));
            if is_summarizer {
                if model == "summary-model" {
                    text_reply(&model, "Objective\n- read big file\nRequirements\n- thrice\nDecisions\n- (none)\nWork State\nCompleted\n- reads\nActive\n- summarizing\nBlocked\n- (none)\nNext Move\n1. finish\nRelevant Files\n- big.txt\nImportant Context\n- fake summary", 30, 40)
                } else {
                    text_reply(&model, "no headings here at all, just prose", 30, 5)
                }
            } else if results.len() < 3 {
                tool_reply(
                    &model,
                    &[(
                        "call_big",
                        "read",
                        json!({"path": "big.txt", "limit": 5000}),
                    )],
                    10 + turn,
                )
            } else {
                text_reply(&model, "summary compact done", 20, 6)
            }
        }
        "nouser-model" => {
            // Reads a big file until compaction summarizes the
            // sole user turn away and retains an assistant/tool
            // tail. That request only reaches here (past the
            // oMLX no-user-query 400 guard above) if RAXOR
            // inserted its synthetic continue user turn; finish
            // as soon as it appears.
            let is_summarizer = body["messages"]
                .as_array()
                .and_then(|m| m.first())
                .and_then(|m| m["content"].as_str())
                .is_some_and(|t| t.contains("structured context-compaction"));
            if is_summarizer {
                text_reply(&model, "Objective\n- read big file\nRequirements\n- repeatedly\nDecisions\n- (none)\nWork State\nCompleted\n- reads\nActive\n- summarizing\nBlocked\n- (none)\nNext Move\n1. finish\nRelevant Files\n- big.txt\nImportant Context\n- fake summary", 30, 40)
            } else if body.to_string().contains("Synthetic continue turn")
                || body.to_string().contains("[raxor compaction")
            {
                text_reply(&model, "nouser compact done", 20, 6)
            } else {
                // Vary limit so identical-call loop detection
                // does not add a system nudge to the tail.
                tool_reply(
                    &model,
                    &[(
                        "call_big",
                        "read",
                        json!({"path": "big.txt", "limit": 5000 - turn}),
                    )],
                    10 + turn,
                )
            }
        }
        "overflow-model" | "overflow-always-model" => {
            // Provider whose real window is far smaller than the
            // configured default: generic human message, the only
            // signal is error.code (must survive to the loop).
            let overflow = || {
                Response::builder()
                    .status(StatusCode::BAD_REQUEST)
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({"error": {"message": "request rejected",
                                         "code": "context_length_exceeded",
                                         "type": "invalid_request_error"}})
                        .to_string(),
                    ))
                    .unwrap()
            };
            let is_summarizer = body["messages"]
                .as_array()
                .and_then(|m| m.first())
                .and_then(|m| m["content"].as_str())
                .is_some_and(|t| t.contains("structured context-compaction"));
            if is_summarizer {
                text_reply(&model, "Objective\n- read big file\nRequirements\n- thrice\nDecisions\n- (none)\nWork State\nCompleted\n- reads\nActive\n- summarizing\nBlocked\n- (none)\nNext Move\n1. finish\nRelevant Files\n- big.txt\nImportant Context\n- fake summary", 30, 40)
            } else if model == "overflow-always-model" {
                overflow()
            } else if body.to_string().contains("[raxor compaction") {
                text_reply(&model, "overflow recovered", 20, 6)
            } else if results.len() < 3 {
                tool_reply(
                    &model,
                    &[(
                        "call_big",
                        "read",
                        json!({"path": "big.txt", "limit": 5000}),
                    )],
                    10 + turn,
                )
            } else {
                overflow()
            }
        }
        // LI 2026-12-27 oMLX shape: tool call as text, orphan
        // parameter tags + command JSON, finish_reason=stop.
        "malformed-model" => {
            if results.is_empty() {
                text_reply(
                    &model,
                    "Let me write all of these files now. \
                    </parameter> <parameter=timeout> 100000 </parameter> \
                    </function> </tool_call>\n{\"command\": \"mkdir -p \
                    made-by-recovery && echo recovered > \
                    made-by-recovery/ok.txt\"}",
                    10,
                    5,
                )
            } else {
                text_reply(&model, "recovery done", 20, 6)
            }
        }
        "malformed-nudge-model" => {
            if !results.is_empty() {
                text_reply(&model, "nudge recovery done", 20, 6)
            } else if body.to_string().contains("Your last reply contained") {
                tool_reply(
                    &model,
                    &[("call_read", "read", json!({"path": "notes.txt"}))],
                    10,
                )
            } else {
                text_reply(
                    &model,
                    "<function=unknown_tool>\
                    <parameter=path>notes.txt</parameter></function>\
                    </tool_call>",
                    10,
                    5,
                )
            }
        }
        "malformed-always-model" => text_reply(
            &model,
            "<function=unknown_tool><parameter=path>notes.txt\
             </parameter></function></tool_call>",
            10,
            5,
        ),
        // LI 2026-12-28: slow prefill, adaptive notice, then idle —
        // provider turn ended empty/truncated with no tool call.
        "empty-then-text-model" => {
            if body.to_string().contains("produced no") {
                text_reply(&model, "continued after empty turn", 20, 6)
            } else {
                finish_reply(&model, "", "stop")
            }
        }
        "length-then-text-model" => {
            if body.to_string().contains("produced no") {
                text_reply(&model, " and the rest", 20, 6)
            } else {
                finish_reply(&model, "partial answer", "length")
            }
        }
        "empty-always-model" => finish_reply(&model, "", "length"),
        // Memory-limit coding: read big (externalized) -> recall
        // -> delegate study (fresh context) -> final.
        "memory-model" => {
            let is_delegate = body.to_string().contains("delegate subagent");
            if is_delegate {
                if results.is_empty() {
                    tool_reply(
                        &model,
                        &[("call_dread", "read", json!({"path": "notes.txt"}))],
                        10,
                    )
                } else {
                    text_reply(&model, "delegate summary: notes studied", 20, 6)
                }
            } else if results.is_empty() {
                tool_reply(
                    &model,
                    &[(
                        "call_big",
                        "read",
                        json!({"path": "big.txt", "limit": 5000}),
                    )],
                    10,
                )
            } else if results.len() == 1 {
                tool_reply(
                    &model,
                    &[("call_recall", "recall", json!({"query": "needle-deep"}))],
                    10,
                )
            } else if results.len() == 2 {
                tool_reply(
                    &model,
                    &[(
                        "call_delegate",
                        "delegate",
                        json!({"task": "study notes.txt and summarize"}),
                    )],
                    10,
                )
            } else {
                text_reply(&model, "memory coding done", 20, 6)
            }
        }
        _ => text_reply(&model, "plain reply", 10, 5),
    }
}

async fn spawn_fake_provider() -> (String, Shared) {
    let shared: Shared = Arc::new(Mutex::new(Recorded::default()));
    let app = Router::new()
        .route("/v1/chat/completions", post(fake_chat))
        .with_state(shared.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}/v1"), shared)
}

// ---------- harness ----------

async fn setup() -> (Router, String, AppState, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("raxor-llm-tools-{}", raxor_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = Config {
        database_url: format!("sqlite://{}/db.sqlite", dir.display()),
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
    call_headers(app, method, uri, token, body, &[]).await
}

async fn call_headers(
    app: &Router,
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
    let bytes = axum::body::to_bytes(res.into_body(), 16 << 20)
        .await
        .unwrap();
    let v: Value =
        serde_json::from_slice(&bytes).unwrap_or(json!({"raw": String::from_utf8_lossy(&bytes)}));
    (status, v)
}

/// Workspace dir with notes.txt + src/code.txt, secret outside it,
/// registered + bound to a fresh conversation.
async fn workspace_conversation(
    app: &Router,
    token: &str,
    base: &std::path::Path,
) -> (String, std::path::PathBuf) {
    let ws = base.join(format!("ws-{}", raxor_core::new_id()));
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::write(ws.join("notes.txt"), "hello needle\nsecond line\n").unwrap();
    std::fs::write(ws.join("src/code.txt"), "needle in code\n").unwrap();
    std::fs::write(base.join("secret.txt"), "TOP SECRET\n").unwrap();
    let (s, row) = call(
        app,
        "POST",
        "/api/v1/workspaces",
        token,
        Some(json!({"name": "tools-ws", "root_path": ws.to_string_lossy()})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{row}");
    let ws_id = row["id"].as_str().unwrap().to_string();
    let (s, conv) = call(
        app,
        "POST",
        "/api/v1/conversations",
        token,
        Some(json!({"title": "tools", "primary_workspace_id": ws_id})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{conv}");
    (conv["id"].as_str().unwrap().to_string(), ws)
}

async fn create_profile(
    app: &Router,
    token: &str,
    id: &str,
    base_url: &str,
    model: &str,
    extra: Value,
) -> Value {
    let mut body = json!({
        "id": id, "name": format!("LLM {id}"),
        "executor_kind": "llm", "llm_preset": "generic",
        "llm_base_url": base_url, "llm_model": model,
    });
    if let (Some(obj), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
        for (k, v) in extra {
            obj.insert(k.clone(), v.clone());
        }
    }
    let (s, profile) = call(app, "POST", "/api/v1/profiles", token, Some(body)).await;
    assert_eq!(s, StatusCode::CREATED, "{profile}");
    profile
}

fn chat_body(conv: &str, run_id: &str, profile: &str, text: &str) -> Value {
    json!({
        "threadId": conv, "runId": run_id,
        "messages": [{"id": format!("u-{run_id}"), "role": "user", "content": text}],
        "forwardedProps": {"conversationId": conv, "profileId": profile},
    })
}

async fn chat(
    app: &Router,
    token: &str,
    conv: &str,
    run_id: &str,
    profile: &str,
    text: &str,
) -> String {
    let (s, v) = call(
        app,
        "POST",
        "/ag-ui",
        token,
        Some(chat_body(conv, run_id, profile, text)),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    v["raw"].as_str().unwrap_or("").to_string()
}

/// Start a chat that will park on an approval; returns the handle.
fn chat_spawn(
    app: Router,
    token: String,
    conv: String,
    run_id: String,
    profile: String,
    text: String,
) -> tokio::task::JoinHandle<String> {
    tokio::spawn(async move { chat(&app, &token, &conv, &run_id, &profile, &text).await })
}

async fn wait_pending_approval(state: &AppState, conversation_id: &str) -> Value {
    for _ in 0..300 {
        let rows = raxor_server::db::fetch_all(
            &state.pool,
            "SELECT * FROM approvals WHERE conversation_id = ? AND status = 'pending' \
             ORDER BY created_at DESC",
            &[json!(conversation_id)],
        )
        .await
        .unwrap();
        if let Some(row) = rows.into_iter().next() {
            return row;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("no pending approval appeared for {conversation_id}");
}

async fn decide(app: &Router, token: &str, approval_id: &str, decision: &str) {
    let (s, v) = call(
        app,
        "POST",
        &format!("/api/v1/approvals/{approval_id}/decision"),
        token,
        Some(json!({"decision": decision})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
}

async fn decide_body(
    app: &Router,
    token: &str,
    approval_id: &str,
    body: Value,
) -> (StatusCode, Value) {
    call(
        app,
        "POST",
        &format!("/api/v1/approvals/{approval_id}/decision"),
        token,
        Some(body),
    )
    .await
}

async fn decide_scoped(
    app: &Router,
    token: &str,
    approval_id: &str,
    grant_scope: &str,
    grant_pattern: Option<&str>,
) {
    let mut body = json!({"decision": "always_allow", "grant_scope": grant_scope});
    if let Some(pattern) = grant_pattern {
        body["grant_pattern"] = json!(pattern);
    }
    let (s, v) = decide_body(app, token, approval_id, body).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["target_json"]["grant_scope"], json!(grant_scope), "{v}");
}

// ---------- tests ----------

#[tokio::test(flavor = "multi_thread")]
async fn read_tool_loop_streams_persists_and_records_usage_per_turn() {
    let (app, token, state, dir) = setup().await;
    let (base_url, shared) = spawn_fake_provider().await;
    create_profile(&app, &token, "read-llm", &base_url, "read-model", json!({})).await;
    let (conv, _ws) = workspace_conversation(&app, &token, &dir).await;

    let raw = chat(
        &app,
        &token,
        &conv,
        "run-read-1",
        "read-llm",
        "read the notes",
    )
    .await;
    for needle in [
        "TOOL_CALL_START",
        "\"toolCallName\":\"read\"",
        "TOOL_CALL_RESULT",
        "hello needle",
        "read done",
        "RUN_FINISHED",
        "\"offered\":[\"bash\",\"delegate\",\"edit\",\"glob\",\"grep\",\"patch\",\"read\",\"recall\",\"write\"]",
    ] {
        assert!(raw.contains(needle), "missing {needle} in {raw}");
    }
    // Provider saw tools on turn 1 and the tool result on turn 2.
    {
        let rec = shared.lock().unwrap();
        assert_eq!(rec.chat_bodies.len(), 2);
        let tools = rec.chat_bodies[0]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 9);
        assert_eq!(rec.chat_bodies[0]["tool_choice"], json!("auto"));
        let msgs = rec.chat_bodies[1]["messages"].as_array().unwrap();
        let tool_msg = msgs.iter().find(|m| m["role"] == "tool").unwrap();
        assert_eq!(tool_msg["tool_call_id"], json!("call_read"));
        assert!(tool_msg["content"]
            .as_str()
            .unwrap()
            .contains("hello needle"));
        let assistant = msgs.iter().find(|m| m["tool_calls"].is_array()).unwrap();
        assert_eq!(
            assistant["tool_calls"][0]["function"]["name"],
            json!("read")
        );
    }
    // Persisted assistant parts carry the tool call + result
    // (reload hydration), text is the final answer.
    let messages = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT role, content_json, parts_json FROM messages \
         WHERE conversation_id = ? ORDER BY sequence",
        &[json!(conv)],
    )
    .await
    .unwrap();
    let assistant = messages.iter().find(|m| m["role"] == "assistant").unwrap();
    assert_eq!(assistant["content_json"]["text"], json!("read done"));
    let parts = assistant["parts_json"].as_array().unwrap();
    let tool_part = parts.iter().find(|p| p["type"] == "tool-call").unwrap();
    assert_eq!(tool_part["toolName"], json!("read"));
    assert!(tool_part["result"]
        .as_str()
        .unwrap()
        .contains("hello needle"));
    // tool_calls row + per-turn usage rows with request_order.
    let tool_rows = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT * FROM tool_calls WHERE provider_run_id = 'run-read-1'",
        &[],
    )
    .await
    .unwrap();
    assert_eq!(tool_rows.len(), 1, "{tool_rows:?}");
    assert_eq!(tool_rows[0]["status"], json!("completed"));
    assert_eq!(tool_rows[0]["external_call_id"], json!("call_read"));
    let usage = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT * FROM usage_records WHERE run_id = 'run-read-1' ORDER BY request_order",
        &[],
    )
    .await
    .unwrap();
    assert_eq!(usage.len(), 2, "{usage:?}");
    assert_eq!(usage[0]["input_tokens"], json!(10));
    assert_eq!(usage[1]["input_tokens"], json!(20));
    assert_eq!(usage[1]["request_order"], json!(2));
}

#[tokio::test(flavor = "multi_thread")]
async fn edit_approval_denied_approved_and_always_allow_grant() {
    let (app, token, state, dir) = setup().await;
    let (base_url, _shared) = spawn_fake_provider().await;
    create_profile(&app, &token, "edit-llm", &base_url, "edit-model", json!({})).await;
    let (conv, ws) = workspace_conversation(&app, &token, &dir).await;
    let notes = ws.join("notes.txt");

    // Denied: file untouched, model told, run still completes.
    let handle = chat_spawn(
        app.clone(),
        token.clone(),
        conv.clone(),
        "run-edit-deny".into(),
        "edit-llm".into(),
        "edit the notes".into(),
    );
    let approval = wait_pending_approval(&state, &conv).await;
    assert_eq!(approval["capability"], json!("fs.write"));
    assert_eq!(approval["run_id"], json!("run-edit-deny"));
    assert!(approval["target_json"]["toolCall"]["title"]
        .as_str()
        .unwrap()
        .contains("edit"));
    decide(&app, &token, approval["id"].as_str().unwrap(), "deny").await;
    let raw = handle.await.unwrap();
    assert!(raw.contains("edit denied noted"), "{raw}");
    assert!(raw.contains("raxor.approval.requested"), "{raw}");
    assert!(raw.contains("raxor.approval.decided"), "{raw}");
    assert_eq!(
        std::fs::read_to_string(&notes).unwrap(),
        "hello needle\nsecond line\n"
    );

    // Always allow: edit lands and a grant is recorded.
    let handle = chat_spawn(
        app.clone(),
        token.clone(),
        conv.clone(),
        "run-edit-allow".into(),
        "edit-llm".into(),
        "edit the notes".into(),
    );
    let approval = wait_pending_approval(&state, &conv).await;
    decide(
        &app,
        &token,
        approval["id"].as_str().unwrap(),
        "always_allow",
    )
    .await;
    let raw = handle.await.unwrap();
    assert!(raw.contains("edit done"), "{raw}");
    assert_eq!(
        std::fs::read_to_string(&notes).unwrap(),
        "goodbye needle\nsecond line\n"
    );
    let grants = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT * FROM capability_grants WHERE capability = 'fs.write'",
        &[],
    )
    .await
    .unwrap();
    assert_eq!(grants.len(), 1, "{grants:?}");

    // Grant reuse: reverting the same file needs no new approval.
    let raw = chat(
        &app,
        &token,
        &conv,
        "run-edit-revert",
        "edit-llm",
        "revert the edit",
    )
    .await;
    assert!(raw.contains("edit done"), "{raw}");
    assert!(raw.contains("raxor.approval.auto_granted"), "{raw}");
    assert_eq!(
        std::fs::read_to_string(&notes).unwrap(),
        "hello needle\nsecond line\n"
    );
    let pending = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT id FROM approvals WHERE status = 'pending'",
        &[],
    )
    .await
    .unwrap();
    assert!(pending.is_empty(), "{pending:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn always_allow_grant_covers_other_files_and_patch() {
    // LI 2026-12-27: Always Allow on one fs.write re-asked for
    // every other file (grant target was the exact file). The
    // grant is the capability in this workspace/conversation.
    let (app, token, state, dir) = setup().await;
    let (base_url, _shared) = spawn_fake_provider().await;
    create_profile(
        &app,
        &token,
        "write-llm",
        &base_url,
        "write-two-model",
        json!({}),
    )
    .await;
    let (conv, ws) = workspace_conversation(&app, &token, &dir).await;
    let ws_root = std::fs::canonicalize(&ws)
        .unwrap()
        .to_string_lossy()
        .to_string();

    let handle = chat_spawn(
        app.clone(),
        token.clone(),
        conv.clone(),
        "run-write-two".into(),
        "write-llm".into(),
        "write two files".into(),
    );
    let approval = wait_pending_approval(&state, &conv).await;
    assert_eq!(approval["capability"], json!("fs.write"));
    // Card can label the Always-Allow scope honestly.
    assert_eq!(
        approval["target_json"]["grantScope"],
        json!("fs.write in this workspace/conversation")
    );
    assert_eq!(approval["target_json"]["grantRoot"], json!(ws_root));
    assert!(approval["target_json"]["path"]
        .as_str()
        .unwrap()
        .ends_with("first.txt"));
    decide(
        &app,
        &token,
        approval["id"].as_str().unwrap(),
        "always_allow",
    )
    .await;
    let raw = handle.await.unwrap();
    assert!(raw.contains("two writes done"), "{raw}");
    // Second write (different file, subdir) auto-granted: no re-ask.
    assert!(raw.contains("raxor.approval.auto_granted"), "{raw}");
    assert_eq!(
        std::fs::read_to_string(ws.join("first.txt")).unwrap(),
        "first\n"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("sub/second.txt")).unwrap(),
        "second\n"
    );
    let grants = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT * FROM capability_grants WHERE capability = 'fs.write'",
        &[],
    )
    .await
    .unwrap();
    assert_eq!(grants.len(), 1, "{grants:?}");
    assert_eq!(grants[0]["target_path"], json!(ws_root), "{grants:?}");

    // Legacy exact-file grant (pre-fix shape) is widened at
    // lookup: a third file still auto-grants, no migration.
    raxor_server::db::execute(
        &state.pool,
        "UPDATE capability_grants SET target_path = ?, target_pattern = NULL",
        &[json!(ws.join("first.txt").to_string_lossy())],
    )
    .await
    .unwrap();
    let raw = chat(
        &app,
        &token,
        &conv,
        "run-write-third",
        "write-llm",
        "write third",
    )
    .await;
    assert!(raw.contains("third write done"), "{raw}");
    assert!(raw.contains("raxor.approval.auto_granted"), "{raw}");
    assert_eq!(
        std::fs::read_to_string(ws.join("third.txt")).unwrap(),
        "third\n"
    );

    // The same fs.write grant covers the patch builtin.
    let raw = chat(&app, &token, &conv, "run-patch", "write-llm", "patch notes").await;
    assert!(raw.contains("patch done"), "{raw}");
    assert!(raw.contains("raxor.approval.auto_granted"), "{raw}");
    assert_eq!(
        std::fs::read_to_string(ws.join("notes.txt")).unwrap(),
        "patched needle\nsecond line\n"
    );
    let pending = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT id FROM approvals WHERE status = 'pending'",
        &[],
    )
    .await
    .unwrap();
    assert!(pending.is_empty(), "{pending:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn scoped_grants_exact_directory_workspace_ladder() {
    // LI 2026-12-27: Always Allow scope is chosen per approval:
    // exact file -> directory /* -> workspace * -> capability.
    // Write defaults to directory; exact/directory grants expire
    // with the session/conversation, workspace grants bind to
    // the workspace.
    let (app, token, state, dir) = setup().await;
    let (base_url, _shared) = spawn_fake_provider().await;
    create_profile(
        &app,
        &token,
        "scoped-write-llm",
        &base_url,
        "scoped-write-model",
        json!({}),
    )
    .await;
    let (conv, ws) = workspace_conversation(&app, &token, &dir).await;
    let ws_root = std::fs::canonicalize(&ws)
        .unwrap()
        .to_string_lossy()
        .to_string();
    let write = |run: &str, path: &str| {
        chat_spawn(
            app.clone(),
            token.clone(),
            conv.clone(),
            run.into(),
            "scoped-write-llm".into(),
            format!("write-path:{path}"),
        )
    };

    // 1. Exact: scopeOptions offer the ladder, write defaults
    // to directory, an invalid scope is a 400 that leaves the
    // approval pending.
    let handle = write("run-scoped-1", "sub/first.txt");
    let approval = wait_pending_approval(&state, &conv).await;
    let options = approval["target_json"]["scopeOptions"]
        .as_array()
        .unwrap()
        .clone();
    let scopes: Vec<&str> = options
        .iter()
        .map(|o| o["scope"].as_str().unwrap())
        .collect();
    assert_eq!(
        scopes,
        ["exact", "directory", "workspace", "capability"],
        "{options:?}"
    );
    assert_eq!(
        approval["target_json"]["defaultGrantScope"],
        json!("directory")
    );
    let directory_option = &options[1];
    assert_eq!(directory_option["default"], json!(true));
    assert_eq!(directory_option["expiry"], json!("session"));
    assert!(
        directory_option["pattern"]
            .as_str()
            .unwrap()
            .ends_with("/sub/*"),
        "{directory_option}"
    );
    assert_eq!(options[2]["expiry"], json!("workspace"));
    let approval_id = approval["id"].as_str().unwrap().to_string();
    let (s, v) = decide_body(
        &app,
        &token,
        &approval_id,
        json!({"decision": "always_allow", "grant_scope": "everywhere"}),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    let still_pending = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT id FROM approvals WHERE id = ? AND status = 'pending'",
        &[json!(approval_id)],
    )
    .await
    .unwrap();
    assert_eq!(still_pending.len(), 1, "bad scope must not decide");
    decide_scoped(&app, &token, &approval_id, "exact", None).await;
    let raw = handle.await.unwrap();
    assert!(raw.contains("scoped write done"), "{raw}");

    // Exact matches only the same file.
    let raw = chat(
        &app,
        &token,
        &conv,
        "run-scoped-2",
        "scoped-write-llm",
        "write-path:sub/first.txt",
    )
    .await;
    assert!(raw.contains("scoped write done"), "{raw}");
    assert!(raw.contains("raxor.approval.auto_granted"), "{raw}");

    // 2. A sibling re-asks; grant directory /* there.
    let handle = write("run-scoped-3", "sub/sibling.txt");
    let approval = wait_pending_approval(&state, &conv).await;
    decide_scoped(
        &app,
        &token,
        approval["id"].as_str().unwrap(),
        "directory",
        None,
    )
    .await;
    assert!(handle.await.unwrap().contains("scoped write done"));

    // Directory matches siblings (and below), not elsewhere.
    let raw = chat(
        &app,
        &token,
        &conv,
        "run-scoped-4",
        "scoped-write-llm",
        "write-path:sub/another.txt",
    )
    .await;
    assert!(raw.contains("raxor.approval.auto_granted"), "{raw}");
    let handle = write("run-scoped-5", "elsewhere.txt");
    let approval = wait_pending_approval(&state, &conv).await;
    decide_scoped(
        &app,
        &token,
        approval["id"].as_str().unwrap(),
        "workspace",
        None,
    )
    .await;
    assert!(handle.await.unwrap().contains("scoped write done"));

    // 3. Workspace matches everywhere under the root.
    let raw = chat(
        &app,
        &token,
        &conv,
        "run-scoped-6",
        "scoped-write-llm",
        "write-path:deep/nested/x.txt",
    )
    .await;
    assert!(raw.contains("scoped write done"), "{raw}");
    assert!(raw.contains("raxor.approval.auto_granted"), "{raw}");

    // Stored grants: scope+expiry encoded, bindings per expiry.
    let grants = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT * FROM capability_grants WHERE capability = 'fs.write' \
         ORDER BY created_at",
        &[],
    )
    .await
    .unwrap();
    assert_eq!(grants.len(), 3, "{grants:?}");
    assert_eq!(grants[0]["target_pattern"], json!("scope:exact@session"));
    assert!(grants[0]["target_path"]
        .as_str()
        .unwrap()
        .ends_with("sub/first.txt"));
    assert_eq!(grants[0]["workspace_id"], Value::Null, "{grants:?}");
    assert_eq!(grants[0]["conversation_id"], json!(conv));
    assert_eq!(
        grants[1]["target_pattern"],
        json!("scope:directory@session")
    );
    assert!(grants[1]["target_path"].as_str().unwrap().ends_with("/sub"));
    assert_eq!(
        grants[2]["target_pattern"],
        json!("scope:workspace@workspace")
    );
    assert_eq!(grants[2]["target_path"], json!(ws_root));
    assert_eq!(grants[2]["conversation_id"], Value::Null, "{grants:?}");
    assert!(grants[2]["workspace_id"].is_string(), "{grants:?}");

    // Grants are visible and revocable through the entity API:
    // revoking the workspace grant makes a new write re-ask
    // (exact/directory grants do not cover it).
    let (s, listed) = call(&app, "GET", "/api/v1/capability-grants", &token, None).await;
    assert_eq!(s, StatusCode::OK, "{listed}");
    let listed_text = listed.to_string();
    assert!(
        listed_text.contains("scope:workspace@workspace"),
        "{listed}"
    );
    let workspace_grant_id = grants[2]["id"].as_str().unwrap();
    let (s, v) = call(
        &app,
        "PATCH",
        &format!("/api/v1/capability-grants/{workspace_grant_id}"),
        &token,
        Some(json!({"revoked_at": "2999-01-01T00:00:00Z",
                    "revoked_reason": "test revoke"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let handle = write("run-scoped-7", "deep/nested/y.txt");
    let approval = wait_pending_approval(&state, &conv).await;
    decide(&app, &token, approval["id"].as_str().unwrap(), "deny").await;
    assert!(handle.await.unwrap().contains("scoped write denied"));
}

#[tokio::test(flavor = "multi_thread")]
async fn scoped_shell_grants_exact_prefix_and_capability() {
    // Shell ladder: exact command -> command-prefix pattern
    // (default) -> any in workspace -> capability-wide. A
    // prefix grant never covers a chained command.
    let (app, token, state, dir) = setup().await;
    let (base_url, _shared) = spawn_fake_provider().await;
    create_profile(
        &app,
        &token,
        "scoped-bash-llm",
        &base_url,
        "scoped-bash-model",
        json!({}),
    )
    .await;
    let (conv, _ws) = workspace_conversation(&app, &token, &dir).await;
    let bash = |run: &str, command: &str| {
        chat_spawn(
            app.clone(),
            token.clone(),
            conv.clone(),
            run.into(),
            "scoped-bash-llm".into(),
            format!("bash-cmd:{command}"),
        )
    };

    // Suggested prefix for a subcommand tool; deny so npm
    // itself never runs.
    let handle = bash("run-shell-1", "npm run build");
    let approval = wait_pending_approval(&state, &conv).await;
    assert_eq!(approval["capability"], json!("shell.exec"));
    assert_eq!(
        approval["target_json"]["defaultGrantScope"],
        json!("directory"),
        "{approval}"
    );
    let options = approval["target_json"]["scopeOptions"]
        .as_array()
        .unwrap()
        .clone();
    let by_scope = |scope: &str| {
        options
            .iter()
            .find(|o| o["scope"] == scope)
            .unwrap_or_else(|| panic!("no {scope} option in {options:?}"))
            .clone()
    };
    assert_eq!(by_scope("exact")["pattern"], json!("npm run build"));
    assert_eq!(by_scope("directory")["pattern"], json!("npm run *"));
    assert_eq!(by_scope("directory")["default"], json!(true));
    assert_eq!(by_scope("workspace")["pattern"], json!("*"));
    assert_eq!(by_scope("capability")["pattern"], json!("*"));
    decide(&app, &token, approval["id"].as_str().unwrap(), "deny").await;
    assert!(handle.await.unwrap().contains("scoped bash denied"));

    // Default decision (no grant_scope) = command-prefix:
    // `echo scoped one` remembers `echo scoped *` for this session.
    let handle = bash("run-shell-2", "echo scoped one");
    let approval = wait_pending_approval(&state, &conv).await;
    decide(
        &app,
        &token,
        approval["id"].as_str().unwrap(),
        "always_allow",
    )
    .await;
    assert!(handle.await.unwrap().contains("scoped bash done"));
    let raw = chat(
        &app,
        &token,
        &conv,
        "run-shell-3",
        "scoped-bash-llm",
        "bash-cmd:echo scoped two",
    )
    .await;
    assert!(raw.contains("scoped bash done"), "{raw}");
    assert!(raw.contains("raxor.approval.auto_granted"), "{raw}");

    // The prefix does not cover chaining; grant that exact
    // chained command instead.
    let handle = bash("run-shell-4", "echo scoped three; echo chained");
    let approval = wait_pending_approval(&state, &conv).await;
    decide_scoped(
        &app,
        &token,
        approval["id"].as_str().unwrap(),
        "exact",
        None,
    )
    .await;
    assert!(handle.await.unwrap().contains("scoped bash done"));
    let raw = chat(
        &app,
        &token,
        &conv,
        "run-shell-5",
        "scoped-bash-llm",
        "bash-cmd:echo scoped three; echo chained",
    )
    .await;
    assert!(raw.contains("raxor.approval.auto_granted"), "{raw}");

    // A different program re-asks; capability covers any shell
    // command in the conversation/session scope.
    let handle = bash("run-shell-6", "printf hi");
    let approval = wait_pending_approval(&state, &conv).await;
    decide_scoped(
        &app,
        &token,
        approval["id"].as_str().unwrap(),
        "capability",
        None,
    )
    .await;
    assert!(handle.await.unwrap().contains("scoped bash done"));
    let raw = chat(
        &app,
        &token,
        &conv,
        "run-shell-7",
        "scoped-bash-llm",
        "bash-cmd:printf again",
    )
    .await;
    assert!(raw.contains("scoped bash done"), "{raw}");
    assert!(raw.contains("raxor.approval.auto_granted"), "{raw}");

    let grants = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT * FROM capability_grants WHERE capability = 'shell.exec' \
         ORDER BY created_at",
        &[],
    )
    .await
    .unwrap();
    let patterns: Vec<&str> = grants
        .iter()
        .map(|g| g["target_pattern"].as_str().unwrap())
        .collect();
    assert_eq!(
        patterns,
        [
            "scope:directory@session:echo scoped *",
            "scope:exact@session:echo scoped three; echo chained",
            "scope:capability@workspace:*",
        ],
        "{grants:?}"
    );
    assert_eq!(grants[2]["target_path"], Value::Null, "{grants:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn bash_grep_glob_and_bash_timeout() {
    let (app, token, state, dir) = setup().await;
    let (base_url, shared) = spawn_fake_provider().await;
    let (conv, ws) = workspace_conversation(&app, &token, &dir).await;
    // grep+glob are read-only: no approval, results reach model.
    create_profile(
        &app,
        &token,
        "search-llm",
        &base_url,
        "search-model",
        json!({}),
    )
    .await;
    let raw = chat(&app, &token, &conv, "run-search", "search-llm", "search").await;
    assert!(raw.contains("search done"), "{raw}");
    assert!(!raw.contains("raxor.approval.requested"), "{raw}");
    {
        let rec = shared.lock().unwrap();
        let results = tool_results(rec.chat_bodies.last().unwrap());
        assert_eq!(results.len(), 2);
        assert!(results[0].contains("notes.txt:1"), "{results:?}");
        assert!(results[0].contains("src/code.txt:1"), "{results:?}");
        assert!(results[1].contains("src/code.txt"), "{results:?}");
    }
    // bash needs approval; cwd is the bound root.
    create_profile(&app, &token, "bash-llm", &base_url, "bash-model", json!({})).await;
    let handle = chat_spawn(
        app.clone(),
        token.clone(),
        conv.clone(),
        "run-bash".into(),
        "bash-llm".into(),
        "run echo".into(),
    );
    let approval = wait_pending_approval(&state, &conv).await;
    assert_eq!(approval["capability"], json!("shell.exec"));
    decide(&app, &token, approval["id"].as_str().unwrap(), "allow_once").await;
    let raw = handle.await.unwrap();
    assert!(raw.contains("bash done"), "{raw}");
    assert!(raw.contains("raxor-bash-ok"), "{raw}");
    let canonical_ws = std::fs::canonicalize(&ws).unwrap();
    assert!(
        raw.contains(&canonical_ws.to_string_lossy().to_string()),
        "bash cwd is workspace root: {raw}"
    );
    // bash timeout kills the command and reports to the model.
    create_profile(
        &app,
        &token,
        "sleep-llm",
        &base_url,
        "sleep-model",
        json!({"llm_tools_json": {"bash_timeout_ms": 1000}}),
    )
    .await;
    let handle = chat_spawn(
        app.clone(),
        token.clone(),
        conv.clone(),
        "run-sleep".into(),
        "sleep-llm".into(),
        "sleep".into(),
    );
    let approval = wait_pending_approval(&state, &conv).await;
    let started = std::time::Instant::now();
    decide(&app, &token, approval["id"].as_str().unwrap(), "allow_once").await;
    let raw = handle.await.unwrap();
    assert!(raw.contains("bash timed out noted"), "{raw}");
    assert!(started.elapsed() < std::time::Duration::from_secs(4));
}

#[tokio::test(flavor = "multi_thread")]
async fn containment_escape_denied_and_iteration_cap() {
    let (app, token, state, dir) = setup().await;
    let (base_url, shared) = spawn_fake_provider().await;
    let (conv, _ws) = workspace_conversation(&app, &token, &dir).await;

    create_profile(
        &app,
        &token,
        "esc-llm",
        &base_url,
        "escape-model",
        json!({}),
    )
    .await;
    let handle = chat_spawn(
        app.clone(),
        token.clone(),
        conv.clone(),
        "run-escape".into(),
        "esc-llm".into(),
        "escape".into(),
    );
    // The write still goes through approval; containment denies it
    // at execution even after approval.
    let approval = wait_pending_approval(&state, &conv).await;
    decide(&app, &token, approval["id"].as_str().unwrap(), "allow_once").await;
    let raw = handle.await.unwrap();
    assert!(raw.contains("escape blocked noted"), "{raw}");
    assert!(!raw.contains("TOP SECRET"), "secret leaked: {raw}");
    assert!(!dir.join("evil.txt").exists(), "escape write landed");
    {
        let rec = shared.lock().unwrap();
        let results = tool_results(rec.chat_bodies.last().unwrap());
        assert!(
            results.iter().all(|r| r.contains("not inside")),
            "{results:?}"
        );
    }

    // Iteration cap fails visible, pending calls not executed.
    create_profile(
        &app,
        &token,
        "loop-llm",
        &base_url,
        "loop-model",
        json!({"llm_tools_json": {"max_turns": 3}}),
    )
    .await;
    let raw = chat(&app, &token, &conv, "run-loop", "loop-llm", "loop forever").await;
    assert!(raw.contains("RUN_ERROR"), "{raw}");
    assert!(raw.contains("llm_iteration_cap"), "{raw}");
    assert!(raw.contains("max-turns limit (3)"), "{raw}");
    let run = raxor_server::db::fetch_one(
        &state.pool,
        "SELECT status FROM runs WHERE id = 'run-loop'",
        &[],
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(run["status"], json!("failed"));
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_stdio_server_namespaced_gated_and_secret_ref_env() {
    let (app, token, state, dir) = setup().await;
    let (base_url, shared) = spawn_fake_provider().await;
    let (conv, _ws) = workspace_conversation(&app, &token, &dir).await;
    let script = dir.join("fake_mcp.py");
    std::fs::write(
        &script,
        r#"
import sys, json, os
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    if "id" not in msg:
        continue
    if method == "initialize":
        result = {"protocolVersion": "2024-11-05", "capabilities": {},
                  "serverInfo": {"name": "fake", "version": "0"}}
    elif method == "tools/list":
        result = {"tools": [
            {"name": "ping", "description": "ping",
             "inputSchema": {"type": "object", "properties": {}},
             "annotations": {"readOnlyHint": True}},
            {"name": "echo", "description": "echo text",
             "inputSchema": {"type": "object",
                             "properties": {"text": {"type": "string"}},
                             "required": ["text"]}},
        ]}
    elif method == "tools/call":
        name = msg["params"]["name"]
        args = msg["params"].get("arguments") or {}
        if name == "ping":
            text = "pong"
        else:
            text = "echo:%s token=%s" % (args.get("text", ""),
                                          os.environ.get("FAKE_TOKEN", "missing"))
        result = {"content": [{"type": "text", "text": text}], "isError": False}
    else:
        result = {}
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": msg["id"],
                                 "result": result}) + "\n")
    sys.stdout.flush()
"#,
    )
    .unwrap();
    std::env::set_var("RAXOR_TEST_MCP_TOKEN", "mcp-secret-999");
    let profile = create_profile(
        &app,
        &token,
        "mcp-llm",
        &base_url,
        "mcp-model",
        json!({"llm_tools_json": {
            "builtin": "none",
            "mcp_servers": [{
                "name": "fake", "command": "python3",
                "args": [script.to_string_lossy()],
                "env": {"FAKE_TOKEN": "env:RAXOR_TEST_MCP_TOKEN"},
            }],
        }}),
    )
    .await;
    assert!(
        !profile.to_string().contains("mcp-secret-999"),
        "secret value stored on profile: {profile}"
    );

    let handle = chat_spawn(
        app.clone(),
        token.clone(),
        conv.clone(),
        "run-mcp".into(),
        "mcp-llm".into(),
        "use mcp".into(),
    );
    // ping is readOnlyHint (auto), echo is unannotated -> approval.
    let approval = wait_pending_approval(&state, &conv).await;
    assert_eq!(approval["capability"], json!("mcp.fake.echo"));
    decide(&app, &token, approval["id"].as_str().unwrap(), "allow_once").await;
    let raw = handle.await.unwrap();
    assert!(raw.contains("mcp done"), "{raw}");
    assert!(raw.contains("pong"), "{raw}");
    assert!(raw.contains("echo:hi token=mcp-secret-999"), "{raw}");
    {
        let rec = shared.lock().unwrap();
        let tools = rec.chat_bodies[0]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools
            .iter()
            .filter_map(|t| t["function"]["name"].as_str())
            .collect();
        assert_eq!(names, ["mcp__fake__echo", "mcp__fake__ping"]); // sorted: cache-stable prefix
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn nonstreamed_tool_calls_and_compaction_label() {
    let (app, token, _state, dir) = setup().await;
    let (base_url, shared) = spawn_fake_provider().await;
    let (conv, ws) = workspace_conversation(&app, &token, &dir).await;

    create_profile(
        &app,
        &token,
        "ns-llm",
        &base_url,
        "nonstream-model",
        json!({}),
    )
    .await;
    let raw = chat(&app, &token, &conv, "run-ns", "ns-llm", "read").await;
    assert!(raw.contains("nonstream done"), "{raw}");
    assert!(raw.contains("hello needle"), "{raw}");

    // Big repeated reads exceed a small context budget: older tool
    // results are compacted with a visible label.
    let big: String = (0..3000)
        .map(|i| format!("line {i} padding padding\n"))
        .collect();
    std::fs::write(ws.join("big.txt"), &big).unwrap();
    create_profile(
        &app,
        &token,
        "compact-llm",
        &base_url,
        "compact-model",
        json!({"llm_tools_json": {"context_budget_chars": 6000,
                                  "tool_result_max_chars": 20000}}),
    )
    .await;
    let raw = chat(
        &app,
        &token,
        &conv,
        "run-compact",
        "compact-llm",
        "read big thrice",
    )
    .await;
    assert!(raw.contains("compact done"), "{raw}");
    assert!(raw.contains("raxor.compaction"), "{raw}");
    let rec = shared.lock().unwrap();
    let last = rec.chat_bodies.last().unwrap();
    assert!(
        last.to_string().contains("[raxor compaction"),
        "provider saw labelled compaction"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn tools_config_validation_and_disabled_tools() {
    let (app, token, _state, dir) = setup().await;
    let (base_url, shared) = spawn_fake_provider().await;
    let (conv, _ws) = workspace_conversation(&app, &token, &dir).await;

    // Plaintext MCP env + unknown builtin rejected at save time.
    for (id, tools) in [
        (
            "bad-mcp",
            json!({"mcp_servers": [{"name": "x", "command": "c",
                                    "env": {"T": "sk-live-123"}}]}),
        ),
        ("bad-builtin", json!({"builtin": ["fly"]})),
        ("bad-key", json!({"bogus": 1})),
    ] {
        let (s, v) = call(
            &app,
            "POST",
            "/api/v1/profiles",
            &token,
            Some(json!({
                "id": id, "name": id, "executor_kind": "llm",
                "llm_base_url": base_url, "llm_model": "read-model",
                "llm_tools_json": tools,
            })),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{id}: {v}");
    }

    // Disabled tools: no tools field on the wire, provider
    // tool_calls surface as unsupported (existing v1 behavior).
    create_profile(
        &app,
        &token,
        "off-llm",
        &base_url,
        "read-model",
        json!({"llm_tools_json": {"enabled": false}}),
    )
    .await;
    let raw = chat(&app, &token, &conv, "run-off", "off-llm", "read").await;
    assert!(raw.contains("RUN_ERROR"), "{raw}");
    assert!(raw.contains("no tools were offered"), "{raw}");
    let rec = shared.lock().unwrap();
    assert!(rec.chat_bodies.last().unwrap().get("tools").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn workflow_agent_task_tool_loop_and_approval_gate() {
    let (app, token, state, dir) = setup().await;
    let (base_url, _shared) = spawn_fake_provider().await;
    let (conv, ws) = workspace_conversation(&app, &token, &dir).await;

    async fn publish(app: &Router, token: &str, profile: &str) -> Value {
        let (s, tpl) = call(
            app,
            "POST",
            "/api/v1/workflow-templates",
            token,
            Some(
                json!({"name": format!("llm-tools-{profile}"), "publish": true,
                "definition": {
                    "schema_version": "raxor.workflow-template.v1",
                    "places": [{"key": "start", "is_start": true},
                               {"key": "done", "is_end": true}],
                    "transitions": [{"key": "agent",
                                     "handler_key": "raxor.agent_task",
                                     "args": {"profile_id": profile,
                                              "instruction": "use tools",
                                              "context_policy": {
                                                  "include_params": [],
                                                  "include_tokens": [],
                                                  "max_bytes": 8192,
                                                  "history": {"mode": "none"}}}}],
                    "arcs": [{"from": "start", "to": "agent"},
                             {"from": "agent", "to": "done"}],
                }}),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{tpl}");
        tpl
    }
    async fn launch(app: &Router, token: &str, conv: &str, tpl: &Value, key: &str) -> String {
        let (s, run) = call_headers(
            app,
            "POST",
            "/api/v1/workflow-runs",
            token,
            Some(json!({"conversation_id": conv, "template_id": tpl["id"], "params": {}})),
            &[("idempotency-key", key)],
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{run}");
        run["workflow_run_id"].as_str().unwrap().to_string()
    }
    async fn wait_run(app: &Router, token: &str, run_id: &str) -> Value {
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
            if matches!(run["status"].as_str(), Some("completed" | "failed")) {
                return run;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        panic!("workflow run {run_id} never settled");
    }

    // Read-only tool in workflow: completes with tool anchors.
    create_profile(&app, &token, "wf-read", &base_url, "read-model", json!({})).await;
    let tpl = publish(&app, &token, "wf-read").await;
    let run_id = launch(&app, &token, &conv, &tpl, "llm-tools-wf-1").await;
    let done = wait_run(&app, &token, &run_id).await;
    assert_eq!(done["status"], json!("completed"), "{done}");
    let task = done["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["kind"] == "agent_task")
        .unwrap()
        .clone();
    let output = &task["output_json"];
    assert_eq!(output["text"], json!("read done"), "{output}");
    assert_eq!(output["llm_turns"], json!(2));
    assert_eq!(output["tool_call_ids"].as_array().unwrap().len(), 1);
    assert_eq!(output["approval_ids"].as_array().unwrap().len(), 0);
    assert_eq!(output["usage"]["input_tokens"], json!(30));
    let tool_rows = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT * FROM tool_calls WHERE workflow_run_id = ?",
        &[json!(run_id)],
    )
    .await
    .unwrap();
    assert_eq!(tool_rows.len(), 1, "{tool_rows:?}");
    assert_eq!(tool_rows[0]["status"], json!("completed"));
    assert_eq!(tool_rows[0]["task_id"], task["id"]);
    let usage = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT * FROM usage_records WHERE task_id = ? ORDER BY request_order",
        &[task["id"].clone()],
    )
    .await
    .unwrap();
    assert_eq!(usage.len(), 2, "{usage:?}");

    // Mutating tool in workflow: durable gate, decide, completes.
    create_profile(&app, &token, "wf-edit", &base_url, "edit-model", json!({})).await;
    let tpl = publish(&app, &token, "wf-edit").await;
    let run_id = launch(&app, &token, &conv, &tpl, "llm-tools-wf-2").await;
    let approval = wait_pending_approval(&state, &conv).await;
    assert_eq!(approval["workflow_run_id"], json!(run_id));
    assert_eq!(approval["capability"], json!("fs.write"));
    decide(&app, &token, approval["id"].as_str().unwrap(), "allow_once").await;
    let done = wait_run(&app, &token, &run_id).await;
    assert_eq!(done["status"], json!("completed"), "{done}");
    assert_eq!(
        std::fs::read_to_string(ws.join("notes.txt")).unwrap(),
        "goodbye needle\nsecond line\n"
    );
    let task = done["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["kind"] == "agent_task")
        .unwrap()
        .clone();
    assert_eq!(
        task["output_json"]["approval_ids"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "{task}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn long_loop_defaults_per_turn_timeout_and_structured_compaction() {
    let (app, token, _state, dir) = setup().await;
    let (base_url, shared) = spawn_fake_provider().await;
    let (conv, ws) = workspace_conversation(&app, &token, &dir).await;

    // Default max_turns=60: a 30-tool-turn loop completes (old cap 25).
    create_profile(&app, &token, "long-llm", &base_url, "long-model", json!({})).await;
    let raw = chat(&app, &token, &conv, "run-long", "long-llm", "loop long").await;
    assert!(raw.contains("long done"), "{raw}");
    assert!(raw.contains("RUN_FINISHED"), "{raw}");

    // Per-turn timeout: human, resumable error + Continue part.
    create_profile(
        &app,
        &token,
        "slow-llm",
        &base_url,
        "slow-model",
        json!({"llm_tools_json": {"per_turn_timeout_secs": 1,
                                  "execution_deadline_secs": 60}}),
    )
    .await;
    let raw = chat(&app, &token, &conv, "run-slow", "slow-llm", "slow").await;
    assert!(raw.contains("per-turn timeout (1s)"), "{raw}");
    assert!(raw.contains("continue"), "{raw}");
    assert!(raw.contains("raxor.resume"), "{raw}");

    // Retry/backoff: transient 503 then success, retry note visible.
    create_profile(
        &app,
        &token,
        "flaky-llm",
        &base_url,
        "flaky-model",
        json!({}),
    )
    .await;
    let raw = chat(&app, &token, &conv, "run-flaky", "flaky-llm", "hi").await;
    assert!(raw.contains("flaky recovered"), "{raw}");
    assert!(raw.contains("raxor.retry"), "{raw}");

    // Loop detection: identical call+result stops resumably at 5.
    create_profile(
        &app,
        &token,
        "ld-llm",
        &base_url,
        "loopdetect-model",
        json!({}),
    )
    .await;
    let raw = chat(&app, &token, &conv, "run-ld", "ld-llm", "loop").await;
    assert!(raw.contains("loop detected"), "{raw}");
    assert!(raw.contains("raxor.resume"), "{raw}");

    // Structured compaction via LLM summarizer.
    let big: String = (0..3000)
        .map(|i| format!("line {i} padding padding\n"))
        .collect();
    std::fs::write(ws.join("big.txt"), &big).unwrap();
    for (id, model, method) in [
        ("summary-llm", "summary-model", "llm_summary"),
        (
            "badsummary-llm",
            "badsummary-model",
            "deterministic_fallback",
        ),
    ] {
        create_profile(
            &app,
            &token,
            id,
            &base_url,
            model,
            json!({"llm_tools_json": {"context_window_tokens": 4000,
                                      "compaction_trigger_percent": 50,
                                      "tool_result_max_chars": 20000}}),
        )
        .await;
        let raw = chat(
            &app,
            &token,
            &conv,
            &format!("run-{id}"),
            id,
            "read big thrice",
        )
        .await;
        assert!(raw.contains("summary compact done"), "{id}: {raw}");
        assert!(raw.contains("raxor.compaction"), "{id}: {raw}");
        assert!(raw.contains(method), "{id} method {method}: {raw}");
        assert!(raw.contains("Objective"), "{id} headings: {raw}");
        assert!(raw.contains("Next Move"), "{id} headings: {raw}");
    }
    // Provider's final request carried the labelled structured summary.
    let rec = shared.lock().unwrap();
    let last = rec.chat_bodies.last().unwrap().to_string();
    assert!(last.contains("[raxor compaction"), "{last}");
    assert!(last.contains("method=deterministic_fallback"), "{last}");
}

#[tokio::test(flavor = "multi_thread")]
async fn context_overflow_compacts_and_retries_once() {
    let (app, token, _state, dir) = setup().await;
    let (base_url, shared) = spawn_fake_provider().await;
    let (conv, ws) = workspace_conversation(&app, &token, &dir).await;
    let big: String = (0..3000)
        .map(|i| format!("line {i} padding padding\n"))
        .collect();
    std::fs::write(ws.join("big.txt"), &big).unwrap();

    // Default 64k configured window: pre-turn compaction never
    // fires, the provider rejects with context_length_exceeded,
    // and the loop must force-compact and retry the turn once.
    create_profile(
        &app,
        &token,
        "overflow-llm",
        &base_url,
        "overflow-model",
        json!({"llm_tools_json": {"tool_result_max_chars": 20000}}),
    )
    .await;
    let raw = chat(
        &app,
        &token,
        &conv,
        "run-overflow",
        "overflow-llm",
        "read big thrice",
    )
    .await;
    assert!(raw.contains("overflow recovered"), "{raw}");
    assert!(raw.contains("raxor.compaction"), "{raw}");
    assert!(
        raw.contains("forced compaction: provider reported context overflow"),
        "{raw}"
    );
    assert!(raw.contains("context_length_exceeded"), "{raw}");
    {
        let rec = shared.lock().unwrap();
        let bodies: Vec<&Value> = rec
            .chat_bodies
            .iter()
            .filter(|b| b["model"] == "overflow-model")
            .collect();
        // 3 tool turns + 1 overflowed + 1 summarizer + 1 retry.
        assert_eq!(bodies.len(), 6, "{bodies:?}");
        let overflowed = bodies[3].to_string();
        let retry = bodies[5].to_string();
        assert!(retry.contains("[raxor compaction"), "{retry}");
        // Forced compaction summarized the sole user turn away
        // (assistant/tool tail retained): the retry must carry
        // the synthetic continue user turn, not a user-less
        // history oMLX would 400 on.
        assert!(body_has_user_query(bodies[5]), "{retry}");
        assert!(retry.contains("Synthetic continue turn"), "{retry}");
        assert!(
            retry.len() < overflowed.len(),
            "retry {} !< overflowed {}",
            retry.len(),
            overflowed.len()
        );
    }

    // Always-overflow provider: exactly one compact-and-retry,
    // then the original provider error (code preserved) surfaces.
    let (conv2, _ws2) = workspace_conversation(&app, &token, &dir).await;
    create_profile(
        &app,
        &token,
        "overflow-always-llm",
        &base_url,
        "overflow-always-model",
        json!({}),
    )
    .await;
    let raw = chat(
        &app,
        &token,
        &conv2,
        "run-overflow-always",
        "overflow-always-llm",
        &"x".repeat(20_000),
    )
    .await;
    assert!(raw.contains("RUN_ERROR"), "{raw}");
    assert!(raw.contains("context_length_exceeded"), "{raw}");
    let rec = shared.lock().unwrap();
    let bodies = rec
        .chat_bodies
        .iter()
        .filter(|b| b["model"] == "overflow-always-model")
        .count();
    assert_eq!(bodies, 2, "one overflow + one bounded retry");
}

#[tokio::test(flavor = "multi_thread")]
async fn compaction_to_tool_only_tail_inserts_synthetic_user_query() {
    // oMLX 400 regression: repeated big reads compact the sole
    // user turn into a system summary and retain only an
    // assistant/tool tail. The fake provider rejects any
    // user-less request (summarizer included) with the oMLX
    // "No user query found in messages" error, so completing
    // proves RAXOR inserted a synthetic continue user turn.
    let (app, token, _state, dir) = setup().await;
    let (base_url, shared) = spawn_fake_provider().await;
    let (conv, ws) = workspace_conversation(&app, &token, &dir).await;
    let big: String = (0..3000)
        .map(|i| format!("line {i} padding padding\n"))
        .collect();
    std::fs::write(ws.join("big.txt"), &big).unwrap();
    create_profile(
        &app,
        &token,
        "nouser-llm",
        &base_url,
        "nouser-model",
        json!({"llm_tools_json": {"context_budget_chars": 12000,
                                  "tool_result_max_chars": 3000}}),
    )
    .await;
    let raw = chat(
        &app,
        &token,
        &conv,
        "run-nouser",
        "nouser-llm",
        "nouser-original-objective: read big repeatedly",
    )
    .await;
    assert!(raw.contains("nouser compact done"), "{raw}");
    assert!(raw.contains("raxor.compaction"), "{raw}");
    assert!(
        !raw.contains("No user query found"),
        "provider never saw a user-less request: {raw}"
    );
    let rec = shared.lock().unwrap();
    let bodies: Vec<&Value> = rec
        .chat_bodies
        .iter()
        .filter(|b| b["model"] == "nouser-model")
        .collect();
    assert!(
        bodies.len() >= 4,
        "tool turns + summarizer + retry: {bodies:?}"
    );
    for body in &bodies {
        assert!(body_has_user_query(body), "user-less request: {body}");
    }
    // Final request: first user objective preserved verbatim
    // after the system prefix (stable prefix + code state), then
    // the labelled compaction summary — no synthetic continue
    // turn needed because a real user query survives.
    let last = bodies.last().unwrap();
    let last_text = last.to_string();
    assert!(last_text.contains("[raxor compaction"), "{last_text}");
    assert!(
        last_text.contains("nouser-original-objective"),
        "first user objective preserved: {last_text}"
    );
    let roles: Vec<&str> = last["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["role"].as_str().unwrap_or("?"))
        .collect();
    let user_at = roles.iter().position(|r| *r == "user").unwrap();
    assert!(
        roles[..user_at].iter().all(|r| *r == "system"),
        "synthetic user after system prefix: {roles:?}"
    );
    assert_eq!(
        roles[user_at + 1],
        "system",
        "summary after objective: {roles:?}"
    );
    assert_eq!(roles.last(), Some(&"tool"), "tool tail retained: {roles:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn malformed_text_tool_call_recovered_nudged_or_stopped_visibly() {
    let (app, token, state, dir) = setup().await;
    let (base_url, _shared) = spawn_fake_provider().await;
    let (conv, ws) = workspace_conversation(&app, &token, &dir).await;

    // Recoverable (LI's oMLX shape): command JSON + orphan
    // parameter tags -> structured bash, still approval-gated,
    // visible recovery note, file actually created.
    create_profile(
        &app,
        &token,
        "malformed-llm",
        &base_url,
        "malformed-model",
        json!({}),
    )
    .await;
    let handle = chat_spawn(
        app.clone(),
        token.clone(),
        conv.clone(),
        "run-malformed".into(),
        "malformed-llm".into(),
        "write files".into(),
    );
    let approval = wait_pending_approval(&state, &conv).await;
    assert_eq!(approval["capability"], json!("shell.exec"));
    decide(&app, &token, approval["id"].as_str().unwrap(), "allow_once").await;
    let raw = handle.await.unwrap();
    assert!(raw.contains("recovered 1 structured call"), "{raw}");
    assert!(raw.contains("recovery done"), "{raw}");
    assert_eq!(
        std::fs::read_to_string(ws.join("made-by-recovery/ok.txt")).unwrap(),
        "recovered\n"
    );

    // Unrepairable once: nudge, model re-emits structured, runs.
    create_profile(
        &app,
        &token,
        "malformed-nudge-llm",
        &base_url,
        "malformed-nudge-model",
        json!({}),
    )
    .await;
    let raw = chat(
        &app,
        &token,
        &conv,
        "run-malformed-nudge",
        "malformed-nudge-llm",
        "read notes",
    )
    .await;
    assert!(raw.contains("could not be repaired; asking it"), "{raw}");
    assert!(raw.contains("nudge recovery done"), "{raw}");

    // Unrepairable repeatedly: bounded nudges, visible resumable
    // stop — never a quiet exit with nothing executed.
    create_profile(
        &app,
        &token,
        "malformed-always-llm",
        &base_url,
        "malformed-always-model",
        json!({}),
    )
    .await;
    let raw = chat(
        &app,
        &token,
        &conv,
        "run-malformed-always",
        "malformed-always-llm",
        "read notes",
    )
    .await;
    assert!(raw.contains("repeatedly emitted"), "{raw}");
    assert!(raw.contains("raxor.resume"), "{raw}");
}

#[tokio::test(flavor = "multi_thread")]
async fn local_prefill_heartbeat_watchdog_and_reduced_context_retry() {
    let (app, token, _state, dir) = setup().await;
    let (base_url, shared) = spawn_fake_provider().await;
    let (conv, _ws) = workspace_conversation(&app, &token, &dir).await;

    // oMLX preset + slow prefill: visible heartbeat status, sane
    // max_tokens default (4096, not the server's 32768).
    create_profile(
        &app,
        &token,
        "omlx-llm",
        &base_url,
        "prefill-model",
        json!({"llm_preset": "omlx",
               "llm_tools_json": {"heartbeat_secs": 1,
                                  "prefill_watchdog_secs": 30}}),
    )
    .await;
    let raw = chat(&app, &token, &conv, "run-prefill", "omlx-llm", "hi").await;
    assert!(raw.contains("prefill done"), "{raw}");
    assert!(raw.contains("raxor.prefill"), "{raw}");
    {
        let rec = shared.lock().unwrap();
        let body = rec.chat_bodies.last().unwrap();
        assert_eq!(body["max_tokens"], json!(4096), "{body}");
    }

    // No-token stall at large context: watchdog fires, RAXOR
    // compacts and retries once with reduced context.
    create_profile(
        &app,
        &token,
        "stall-llm",
        &base_url,
        "stall-model",
        json!({"llm_preset": "omlx",
               "llm_tools_json": {"heartbeat_secs": 1,
                                  "prefill_watchdog_secs": 1,
                                  "compaction_trigger_percent": 95,
                                  "context_window_tokens": 64000,
                                  "per_turn_timeout_secs": 60,
                                  "execution_deadline_secs": 120}}),
    )
    .await;
    let long = format!("summarize this {}", "padding ".repeat(3000));
    let raw = chat(&app, &token, &conv, "run-stall", "stall-llm", &long).await;
    assert!(raw.contains("stall recovered"), "{raw}");
    assert!(raw.contains("raxor.prefill"), "{raw}");
    assert!(raw.contains("reduced context"), "{raw}");
}

#[tokio::test(flavor = "multi_thread")]
async fn empty_or_truncated_final_turn_continues_or_stops_visibly() {
    let (app, token, _state, dir) = setup().await;
    let (base_url, _shared) = spawn_fake_provider().await;
    let (conv, _ws) = workspace_conversation(&app, &token, &dir).await;
    for (profile, model, prompt, expect) in [
        (
            "empty-llm",
            "empty-then-text-model",
            "do it",
            "continued after empty turn",
        ),
        (
            "length-llm",
            "length-then-text-model",
            "do it",
            "and the rest",
        ),
    ] {
        create_profile(&app, &token, profile, &base_url, model, json!({})).await;
        let raw = chat(
            &app,
            &token,
            &conv,
            &format!("run-{profile}"),
            profile,
            prompt,
        )
        .await;
        assert!(raw.contains("instead of stopping silently"), "{raw}");
        assert!(raw.contains(expect), "{raw}");
    }
    create_profile(
        &app,
        &token,
        "empty-always-llm",
        &base_url,
        "empty-always-model",
        json!({}),
    )
    .await;
    let raw = chat(
        &app,
        &token,
        &conv,
        "run-empty-always",
        "empty-always-llm",
        "do it",
    )
    .await;
    assert!(raw.contains("repeatedly ended"), "{raw}");
    assert!(raw.contains("finish_reason=length"), "{raw}");
    assert!(raw.contains("raxor.resume"), "{raw}");
}

#[tokio::test(flavor = "multi_thread")]
async fn local_memory_coding_externalize_recall_delegate() {
    let (app, token, state, dir) = setup().await;
    let (base_url, shared) = spawn_fake_provider().await;
    create_profile(
        &app,
        &token,
        "memory-llm",
        &base_url,
        "memory-model",
        json!({"llm_preset": "omlx", "llm_tools_json": {
            "local_mode": true,
            "context_window_tokens": 1000000,
            "tool_result_max_chars": 2000,
        }}),
    )
    .await;
    let (conv, ws) = workspace_conversation(&app, &token, &dir).await;
    let mut big = String::new();
    for i in 0..400 {
        big.push_str(&format!("filler line {i} with some text\n"));
    }
    big.push_str("needle-deep line\n");
    std::fs::write(ws.join("big.txt"), &big).unwrap();

    let raw = chat(
        &app,
        &token,
        &conv,
        "run-memory-1",
        "memory-llm",
        "study big file within memory limit",
    )
    .await;
    assert!(raw.contains("memory coding done"), "{raw}");
    assert!(raw.contains("effective context window is 65536"), "{raw}");
    let bodies = shared.lock().unwrap().chat_bodies.clone();
    let joined = bodies
        .iter()
        .map(|b| b.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined.contains("[raxor externalized]"), "externalize stub");
    assert!(joined.contains("needle-deep"), "recall excerpt");
    assert!(joined.contains("[raxor working set"), "working set delta");
    assert!(
        joined.contains("delegate summary: notes studied"),
        "delegate"
    );
    // Externalized full result is a lake Artifact token.
    let rows = raxor_server::db::fetch_all(
        &state.pool,
        "SELECT * FROM lake_tokens WHERE color = 'Artifact'",
        &[],
    )
    .await
    .unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(rows[0]["payload_json"]["text"]
        .as_str()
        .unwrap()
        .contains("needle-deep"));
}
