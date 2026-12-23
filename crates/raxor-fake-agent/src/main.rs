//! Deterministic fake ACP agent (stdio, NDJSON JSON-RPC 2.0) for CI.
//! Behavior keyed on prompt text: "permission" triggers
//! session/request_permission; "tool" emits a tool call; otherwise echoes.
use serde_json::{json, Value};
use std::io::{BufRead, Write};

fn send(out: &mut impl Write, v: &Value) {
    writeln!(out, "{}", v).unwrap();
    out.flush().unwrap();
}
fn result(id: &Value, r: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":r})
}
fn error(id: &Value, code: i64, msg: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":msg}})
}
fn update(out: &mut impl Write, session: &str, upd: Value) {
    send(
        out,
        &json!({"jsonrpc":"2.0","method":"session/update",
        "params":{"sessionId":session,"update":upd}}),
    );
}
fn chunk(out: &mut impl Write, session: &str, text: &str) {
    update(
        out,
        session,
        json!({"sessionUpdate":"agent_message_chunk",
        "content":{"type":"text","text":text}}),
    );
}

fn main() {
    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines();
    let mut out = std::io::stdout().lock();
    let mut session_counter = 0u64;
    while let Some(Ok(line)) = lines.next() {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            send(&mut out, &error(&Value::Null, -32700, "parse error"));
            continue;
        };
        if msg.is_array() {
            send(
                &mut out,
                &error(&Value::Null, -32600, "batch requests not supported"),
            );
            continue;
        }
        let id = msg.get("id").cloned().unwrap_or(Value::Null);
        let method = msg["method"].as_str().unwrap_or("");
        match method {
            "initialize" => {
                let requested = msg["params"]["protocolVersion"].as_i64().unwrap_or(1);
                send(
                    &mut out,
                    &result(
                        &id,
                        json!({
                            "protocolVersion": requested.min(1),
                            "agentCapabilities": {"loadSession": false,
                                "promptCapabilities": {"image": false, "audio": false, "embeddedContext": true}},
                            "agentInfo": {"name": "raxor-fake-agent", "version": "0.1.0"},
                            "authMethods": []
                        }),
                    ),
                );
            }
            "session/new" => {
                session_counter += 1;
                send(
                    &mut out,
                    &result(
                        &id,
                        json!({"sessionId": format!("fake-session-{session_counter}")}),
                    ),
                );
            }
            "session/load" | "session/resume" => {
                send(
                    &mut out,
                    &error(&id, -32601, "loadSession not supported by fake agent"),
                );
            }
            "session/prompt" => {
                let session = msg["params"]["sessionId"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();
                let text: String = msg["params"]["prompt"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|b| b["text"].as_str())
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default();
                // Like real agents (Copilot): session metadata updates
                // around every prompt. These must NOT render as tool cards.
                for upd in [
                    json!({"sessionUpdate":"available_commands_update",
                        "availableCommands":[{"name":"help","description":"Show help"}]}),
                    json!({"sessionUpdate":"current_mode_update","currentModeId":"agent"}),
                    json!({"sessionUpdate":"usage_update","used":128,"size":200000}),
                    json!({"sessionUpdate":"session_info_update","title":"Fake session"}),
                ] {
                    update(&mut out, &session, upd);
                }
                if text.contains("tool") {
                    update(
                        &mut out,
                        &session,
                        json!({"sessionUpdate":"agent_thought_chunk",
                        "content":{"type":"text","text":"Planning the tool calls."}}),
                    );
                }
                chunk(
                    &mut out,
                    &session,
                    &format!(
                        "Hello from fake ACP agent (cwd: {}). ",
                        std::env::current_dir()
                            .map(|p| p.display().to_string())
                            .unwrap_or_default()
                    ),
                );
                if text.contains("tool") || text.contains("permission") {
                    update(
                        &mut out,
                        &session,
                        json!({"sessionUpdate":"tool_call",
                        "toolCallId":"tc-1","title":"Run shell command","kind":"execute",
                        "status":"pending","rawInput":{"command":"echo hello"}}),
                    );
                }
                if text.contains("permission") {
                    // Ask permission and block for the client's response.
                    send(
                        &mut out,
                        &json!({"jsonrpc":"2.0","id":"perm-1",
                        "method":"session/request_permission",
                        "params":{"sessionId":session,
                            "toolCall":{"toolCallId":"tc-1","title":"Run shell command","kind":"execute",
                                "status":"pending","rawInput":{"command":"echo hello"}},
                            "options":[
                                {"optionId":"allow-once","name":"Allow once","kind":"allow_once"},
                                {"optionId":"allow-always","name":"Always allow","kind":"allow_always"},
                                {"optionId":"reject","name":"Reject","kind":"reject_once"}]}}),
                    );
                    let mut decision = "cancelled".to_string();
                    for resp_line in lines.by_ref() {
                        let Ok(resp_line) = resp_line else { break };
                        if let Ok(resp) = serde_json::from_str::<Value>(&resp_line) {
                            if resp["id"] == "perm-1" {
                                decision = resp["result"]["outcome"]["optionId"]
                                    .as_str()
                                    .unwrap_or("cancelled")
                                    .to_string();
                                break;
                            }
                        }
                    }
                    let approved = decision.starts_with("allow");
                    update(
                        &mut out,
                        &session,
                        json!({"sessionUpdate":"tool_call_update",
                        "toolCallId":"tc-1","status": if approved {"completed"} else {"failed"},
                        "content":[{"type":"content","content":{"type":"text",
                            "text": if approved {"hello\n"} else {"denied"}}}]}),
                    );
                    chunk(
                        &mut out,
                        &session,
                        if approved {
                            "Permission granted; command ran."
                        } else {
                            "Permission denied; skipped."
                        },
                    );
                } else if text.contains("tool") {
                    update(
                        &mut out,
                        &session,
                        json!({"sessionUpdate":"tool_call_update",
                        "toolCallId":"tc-1","status":"completed",
                        "content":[{"type":"content","content":{"type":"text","text":"hello\n"}}]}),
                    );
                    // Second step so the tool timeline has >1 entry.
                    update(
                        &mut out,
                        &session,
                        json!({"sessionUpdate":"tool_call",
                        "toolCallId":"tc-2","title":"Read README.md","kind":"read",
                        "status":"completed","rawInput":{"path":"README.md"},
                        "content":[{"type":"content","content":{"type":"text",
                            "text":"# RAXOR\n"}}]}),
                    );
                    chunk(&mut out, &session, "Tool finished.");
                } else {
                    chunk(&mut out, &session, &format!("You said: {text}"));
                }
                send(&mut out, &result(&id, json!({"stopReason":"end_turn"})));
            }
            "session/cancel" => { /* notification, no response */ }
            "" => { /* response to our request; ignore outside prompt */ }
            _ => {
                if !id.is_null() {
                    send(&mut out, &error(&id, -32601, "method not found"));
                }
            }
        }
    }
}
