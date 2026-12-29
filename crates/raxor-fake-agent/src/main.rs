//! Deterministic fake ACP agent (stdio, NDJSON JSON-RPC 2.0) for CI.
//! Behavior keyed on prompt text: "permission" triggers
//! session/request_permission; "tool" emits a tool call; otherwise echoes.
//! E9: advertises session/load + session/resume by default; argv
//! variants for capability/fallback tests: `--caps=both|load|resume|none`,
//! `--reject-resume`, `--reject-load`, `--protocol=2` (answers initialize
//! with v2, which a v1-only client must reject).
use serde_json::{json, Value};
use std::io::{BufRead, Write};

fn send(out: &mut impl Write, v: &Value) {
    // Client may vanish mid-prompt (timeout/unknown-effect tests);
    // a broken pipe is not an agent failure.
    let _ = writeln!(out, "{}", v);
    let _ = out.flush();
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

/// Copilot-like config trio: model + a mode-mirror config option
/// (category "mode", sent for clients without mode support — the UI
/// must dedupe it against session modes) + permissions. Unlabelled
/// these rendered as three mystery dropdowns "Agent/Agent/Manual"
/// (LI 2026-12-24); labelled + deduped they are Mode/Model inline
/// with Permissions in the overflow popover.
fn config_options(
    model: &str,
    mode: &str,
    permissions: &str,
    effort: &str,
    include_effort: bool,
) -> Value {
    // --no-effort: Copilot-like shape (mode/model/permissions, no
    // effort config option) so the UI effort fallback is testable.
    let mut options = json!([
        {"id":"model","name":"Model","description":"Fake model selector",
            "category":"model",
            "kind":{"type":"select","currentValue":model,"options":[
                {"value":"fake-1","name":"Fake 1"},
                {"value":"fake-2","name":"Fake 2"}]}},
        {"id":"mode","name":"Mode","description":"Mirror of session modes",
            "category":"mode",
            "kind":{"type":"select","currentValue":mode,"options":[
                {"value":"agent","name":"Agent"},
                {"value":"ask","name":"Ask"},
                {"value":"plan","name":"Plan"}]}},
        {"id":"effort","name":"Effort","description":"Reasoning effort",
            "category":"thought_level",
            "kind":{"type":"select","currentValue":effort,"options":[
                {"value":"low","name":"Low"},
                {"value":"medium","name":"Medium"},
                {"value":"high","name":"High"}]}},
        {"id":"permissions","name":"Permissions",
            "description":"Tool approval posture",
            "kind":{"type":"select","currentValue":permissions,"options":[
                {"value":"manual","name":"Manual"},
                {"value":"auto","name":"Auto"},
                {"value":"allow-all","name":"Allow all"}]}},
    ]);
    if !include_effort {
        options
            .as_array_mut()
            .unwrap()
            .retain(|o| o["id"] != "effort");
    }
    options
}

/// C6 fixture: an edit tool call carrying two per-file ACP diffs.
fn diff_tool_call() -> Value {
    json!({"toolCallId":"tc-1","title":"Edit greeting files","kind":"edit",
        "status":"pending",
        "locations":[{"path":"greeting.txt"}],
        "rawInput":{"path":"greeting.txt"},
        "content":[
            {"type":"diff","path":"greeting.txt",
             "oldText":"hello world\nsecond line\n",
             "newText":"hello RAXOR\nsecond line\nthird line\n"},
            {"type":"diff","path":"notes.md",
             "oldText":null,
             "newText":"# Notes\n\nCreated by the fake agent.\n"}]})
}

/// C2: act as an MCP client against the raxor-frontend server the
/// bridge passed in session/new mcpServers — the same path a real
/// agent (Copilot/OpenCode) takes. Spawns the stdio server,
/// initialize -> tools/list -> tools/call, returns
/// (tool name, result text, is_error).
fn call_frontend_mcp(server: &Value, want_set: bool) -> Result<(String, String, bool), String> {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    let command = server["command"]
        .as_str()
        .ok_or("mcp server has no command")?;
    let mut cmd = Command::new(command);
    if let Some(args) = server["args"].as_array() {
        cmd.args(args.iter().filter_map(|a| a.as_str()));
    }
    if let Some(env) = server["env"].as_array() {
        for e in env {
            if let (Some(k), Some(v)) = (e["name"].as_str(), e["value"].as_str()) {
                cmd.env(k, v);
            }
        }
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("spawn frontend MCP server: {e}"))?;
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel::<Value>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                if tx.send(v).is_err() {
                    break;
                }
            }
        }
    });
    let mut next_id = 0;
    let mut request = |stdin: &mut std::process::ChildStdin,
                       method: &str,
                       params: Value|
     -> Result<Value, String> {
        next_id += 1;
        let id = next_id;
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
        )
        .map_err(|e| e.to_string())?;
        stdin.flush().map_err(|e| e.to_string())?;
        loop {
            let msg = rx
                .recv_timeout(std::time::Duration::from_secs(120))
                .map_err(|_| format!("frontend MCP {method} timed out"))?;
            if msg["id"].as_i64() == Some(id) {
                if let Some(e) = msg.get("error") {
                    return Err(format!("frontend MCP {method} error: {e}"));
                }
                return Ok(msg["result"].clone());
            }
            // notifications (tools/list_changed) are skipped.
        }
    };
    let outcome = (|| {
        request(
            &mut stdin,
            "initialize",
            json!({"protocolVersion":"2025-03-26","capabilities":{},
                   "clientInfo":{"name":"raxor-fake-agent","version":"0.1.0"}}),
        )?;
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc":"2.0","method":"notifications/initialized"})
        )
        .map_err(|e| e.to_string())?;
        stdin.flush().map_err(|e| e.to_string())?;
        let listed = request(&mut stdin, "tools/list", json!({}))?;
        let tools = listed["tools"].as_array().cloned().unwrap_or_default();
        if tools.is_empty() {
            return Err("no frontend tools registered by the host page".to_string());
        }
        let tool = tools
            .iter()
            .find(|t| t["name"].as_str().unwrap_or("").contains("set") == want_set)
            .unwrap_or(&tools[0]);
        let name = tool["name"].as_str().unwrap_or("").to_string();
        let args = if name.contains("set") {
            json!({"value": "host-set-by-agent"})
        } else {
            json!({})
        };
        let result = request(
            &mut stdin,
            "tools/call",
            json!({"name": name, "arguments": args}),
        )?;
        let text = result["content"]
            .as_array()
            .map(|parts| {
                parts
                    .iter()
                    .filter_map(|p| p["text"].as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();
        Ok((name, text, result["isError"].as_bool().unwrap_or(false)))
    })();
    drop(stdin);
    let _ = child.kill();
    outcome
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let caps = argv
        .iter()
        .find_map(|a| a.strip_prefix("--caps="))
        .unwrap_or("both")
        .to_string();
    let reject_resume = argv.iter().any(|a| a == "--reject-resume");
    let reject_load = argv.iter().any(|a| a == "--reject-load");
    let include_effort = !argv.iter().any(|a| a == "--no-effort");
    let force_protocol: Option<i64> = argv
        .iter()
        .find_map(|a| a.strip_prefix("--protocol="))
        .and_then(|v| v.parse().ok());
    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines();
    let mut out = std::io::stdout().lock();
    let mut session_counter = 0u64;
    let mut frontend_counter = 0u64;
    let mut current_mode = "agent".to_string();
    let mut model = "fake-1".to_string();
    let mut permissions = "manual".to_string();
    let mut effort = "medium".to_string();
    let mut session_cwd = String::new();
    // E9: sessions reattached via load/resume in this process, so the
    // prompt echo can prove which setup path the client took.
    let mut resumed_sessions: Vec<String> = Vec::new();
    let mut loaded_sessions: Vec<String> = Vec::new();
    // C2: mcpServers from session setup (raxor-frontend MCP).
    let mut mcp_servers: Vec<Value> = Vec::new();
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
                let mut agent_caps = json!({
                    "loadSession": caps == "both" || caps == "load",
                    "promptCapabilities": {"image": true, "audio": true, "embeddedContext": true}});
                if caps == "both" || caps == "resume" {
                    agent_caps["sessionCapabilities"] = json!({"resume": {}});
                }
                send(
                    &mut out,
                    &result(
                        &id,
                        json!({
                            "protocolVersion": force_protocol.unwrap_or_else(|| requested.min(1)),
                            "agentCapabilities": agent_caps,
                            "agentInfo": {"name": "raxor-fake-agent", "version": "0.1.0"},
                            "authMethods": []
                        }),
                    ),
                );
            }
            "session/new" => {
                session_counter += 1;
                mcp_servers = msg["params"]["mcpServers"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                session_cwd = msg["params"]["cwd"].as_str().unwrap_or("").to_string();
                send(
                    &mut out,
                    &result(
                        &id,
                        json!({"sessionId": format!("fake-session-{session_counter}"),
                            "modes": {"currentModeId": current_mode,
                                "availableModes": [
                                    {"id":"agent","name":"Agent","description":"Full tool access"},
                                    {"id":"ask","name":"Ask","description":"Read-only answers"},
                                    {"id":"plan","name":"Plan","description":"Plan before acting"}]},
                            "configOptions": config_options(&model, &current_mode, &permissions, &effort, include_effort)}),
                    ),
                );
            }
            "session/load" | "session/resume" => {
                mcp_servers = msg["params"]["mcpServers"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let is_load = method == "session/load";
                let advertised = if is_load {
                    caps == "both" || caps == "load"
                } else {
                    caps == "both" || caps == "resume"
                };
                let sid = msg["params"]["sessionId"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();
                if !advertised {
                    send(
                        &mut out,
                        &error(
                            &id,
                            -32601,
                            "session load/resume not supported by fake agent",
                        ),
                    );
                } else if (is_load && reject_load) || (!is_load && reject_resume) {
                    // Advertised but the agent forgot the session (its
                    // own restart): client must fall back, not fail.
                    send(
                        &mut out,
                        &error(&id, -32000, "session not found (fake agent)"),
                    );
                } else {
                    session_cwd = msg["params"]["cwd"].as_str().unwrap_or("").to_string();
                    if is_load {
                        // Spec: load replays history as session/update
                        // notifications before answering. The bridge
                        // must fold, not re-persist, this replay.
                        update(
                            &mut out,
                            &sid,
                            json!({"sessionUpdate":"user_message_chunk",
                                "content":{"type":"text","text":"Loaded history replay (user)."}}),
                        );
                        update(
                            &mut out,
                            &sid,
                            json!({"sessionUpdate":"agent_message_chunk",
                                "content":{"type":"text","text":"Loaded history replay (agent)."}}),
                        );
                        loaded_sessions.push(sid);
                    } else {
                        resumed_sessions.push(sid);
                    }
                    send(
                        &mut out,
                        &result(
                            &id,
                            json!({"modes": {"currentModeId": current_mode,
                                    "availableModes": [
                                        {"id":"agent","name":"Agent","description":"Full tool access"},
                                        {"id":"ask","name":"Ask","description":"Read-only answers"},
                                        {"id":"plan","name":"Plan","description":"Plan before acting"}]},
                                "configOptions": config_options(&model, &current_mode, &permissions, &effort, include_effort)}),
                        ),
                    );
                }
            }
            "session/prompt" => {
                let session = msg["params"]["sessionId"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();
                let prompt_blocks: Vec<Value> = msg["params"]["prompt"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let full_text: String = prompt_blocks
                    .iter()
                    .filter_map(|b| b["text"].as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                // C1: a labelled branch-history seed block precedes
                // the edited prompt when the agent has no load/resume.
                // Strip it for trigger/echo purposes (history text must
                // not fire tool/permission triggers) and report receipt
                // so tests can prove the seed reached the agent.
                let (full_text, branch_seed_len) =
                    match full_text.split_once("[/raxor branch seed]") {
                        Some((seed, rest)) if seed.contains("[raxor branch seed]") => {
                            (rest.trim().to_string(), seed.len())
                        }
                        _ => (full_text, 0),
                    };
                // C2: frontend tools arrive as a real MCP server in
                // session/new mcpServers, not prompt text (real
                // agents refuse text catalogs, LI 2026-12-25).
                let text = full_text.clone();
                // A5: echo non-text content block types received, so
                // tests can prove attachments reached the agent as
                // ACP image/resource/audio blocks, not flattened text.
                let media_blocks: Vec<&str> = prompt_blocks
                    .iter()
                    .filter_map(|b| b["type"].as_str())
                    .filter(|t| *t != "text")
                    .collect();
                // Like real agents (Copilot): session metadata updates
                // around every prompt. These must NOT render as tool cards.
                let title: String = text.chars().take(40).collect();
                for upd in [
                    json!({"sessionUpdate":"available_commands_update",
                        "availableCommands":[
                            {"name":"help","description":"Show help"},
                            {"name":"compact","description":"Summarize conversation history",
                             "input":{"hint":"focus instructions"}},
                            {"name":"context","description":"Show context window usage"}]}),
                    json!({"sessionUpdate":"current_mode_update","currentModeId":current_mode}),
                    json!({"sessionUpdate":"usage_update","used":42000,"size":200000,
                        "cost":{"amount":0.0123,"currency":"USD"}}),
                    json!({"sessionUpdate":"session_info_update",
                        "title": format!("Fake: {title}")}),
                ] {
                    update(&mut out, &session, upd);
                }
                // WORKFLOW-ADR Pilot fixtures (raxor.agent_task):
                // deterministic failure/retry, dynamic expansion
                // proposals, and a hung tool call for timeout /
                // unknown-effect reconciliation tests.
                if text.contains("workflow-fail-first")
                    && (text.contains("attempt: 1")
                        || text.contains("\"attempt\":1")
                        || text.contains("\"attempt\": 1"))
                {
                    send(
                        &mut out,
                        &error(&id, -32000, "workflow fake failure (attempt 1)"),
                    );
                    continue;
                }
                if text.contains("workflow-expand-invalid") {
                    chunk(&mut out, &session,
                        "```json\n{\"children\":[{\"key\":\"a\",\"handler_key\":\"no.such_handler\"}]}\n```");
                    send(&mut out, &result(&id, json!({"stopReason":"end_turn"})));
                    continue;
                }
                if text.contains("workflow-expand") {
                    chunk(&mut out, &session,
                        "Proposed child work:\n```json\n{\"children\":[                         {\"key\":\"alpha\",\"handler_key\":\"builtin.map\",\"args\":{\"set\":{\"child\":\"alpha\",\"value\":1}},\"input\":{\"seed\":\"a\"}},                         {\"key\":\"beta\",\"handler_key\":\"raxor.agent_task\",\"args\":{\"instruction\":\"child agent echo\"},\"input\":{\"seed\":\"b\"}}]}\n```");
                    send(&mut out, &result(&id, json!({"stopReason":"end_turn"})));
                    continue;
                }
                if text.contains("workflow-hang") {
                    update(
                        &mut out,
                        &session,
                        json!({"sessionUpdate":"tool_call","toolCallId":"tc-hang",
                        "title":"Hung external effect","kind":"execute",
                        "status":"in_progress","rawInput":{"command":"sleep"}}),
                    );
                    std::thread::sleep(std::time::Duration::from_millis(12000));
                    chunk(&mut out, &session, "Hang finished.");
                    send(&mut out, &result(&id, json!({"stopReason":"end_turn"})));
                    continue;
                }
                let parallel = text.contains("parallel");
                let frontend_result = text.starts_with("[frontend tool result]");
                let frontend_call = text.contains("frontend") && !frontend_result;
                if text.contains("tool")
                    && !text.contains("many tools")
                    && !frontend_call
                    && !frontend_result
                {
                    // Plan + notice + subagent + thought + tool all arrive
                    // BEFORE any agent_message_chunk: the client must
                    // initialize the assistant container for early events.
                    update(
                        &mut out,
                        &session,
                        json!({"sessionUpdate":"plan","entries":[
                        {"content":"Inspect workspace","priority":"high","status":"completed"},
                        {"content":"Run shell command","priority":"high","status":"in_progress"},
                        {"content":"Report back","priority":"medium","status":"pending"}]}),
                    );
                    update(
                        &mut out,
                        &session,
                        json!({"sessionUpdate":"notice",
                        "severity":"info","title":"Fake agent notice",
                        "description":"Out-of-band notice, not part of history."}),
                    );
                    update(
                        &mut out,
                        &session,
                        json!({"sessionUpdate":"subagent_update",
                        "sessionId":"fake-child-1","title":"Research helper",
                        "description":"Reads files in parallel",
                        "state":{"status":"working"}}),
                    );
                    update(
                        &mut out,
                        &session,
                        json!({"sessionUpdate":"session_message",
                        "messageId":"child-msg-1",
                        "senderSessionId":"fake-child-1",
                        "content":[{"type":"text",
                            "text":"Child: scanned 3 files, no TODOs found."}]}),
                    );
                    update(
                        &mut out,
                        &session,
                        json!({"sessionUpdate":"agent_thought_chunk",
                        "content":{"type":"text","text":"Planning the tool calls."}}),
                    );
                    update(
                        &mut out,
                        &session,
                        json!({"sessionUpdate":"tool_call",
                        "toolCallId":"tc-1","title":"Run shell command","kind":"execute",
                        "status":"pending","rawInput":{"command":"echo hello"}}),
                    );
                }
                if !parallel {
                    chunk(
                        &mut out,
                        &session,
                        &format!(
                            "Hello from fake ACP agent (cwd: {}). ",
                            if session_cwd.is_empty() {
                                std::env::current_dir()
                                    .map(|p| p.display().to_string())
                                    .unwrap_or_default()
                            } else {
                                session_cwd.clone()
                            }
                        ),
                    );
                }
                if !parallel && branch_seed_len > 0 {
                    chunk(
                        &mut out,
                        &session,
                        &format!("Branch seed received ({branch_seed_len} chars). "),
                    );
                }
                if !parallel && resumed_sessions.contains(&session) {
                    chunk(
                        &mut out,
                        &session,
                        &format!("Session resumed ({session}). "),
                    );
                }
                if !parallel && loaded_sessions.contains(&session) {
                    chunk(&mut out, &session, &format!("Session loaded ({session}). "));
                }
                if !parallel && !media_blocks.is_empty() {
                    chunk(
                        &mut out,
                        &session,
                        &format!("Received content blocks: {}.", media_blocks.join(",")),
                    );
                }
                if parallel {
                    // Causal-order fixture: reasoning -> concurrent
                    // batch of 3 reads -> reasoning (based on results)
                    // -> 1 sequential tool -> final response.
                    let thought = |out: &mut _, text: &str| {
                        update(
                            out,
                            &session,
                            json!({"sessionUpdate":"agent_thought_chunk",
                            "content":{"type":"text","text":text}}),
                        );
                    };
                    thought(&mut out, "Fan out three reads in parallel.");
                    for (tc, title) in [
                        ("tc-p1", "Viewing alpha.md"),
                        ("tc-p2", "Viewing beta.md"),
                        ("tc-p3", "Finding gamma files"),
                    ] {
                        update(
                            &mut out,
                            &session,
                            json!({"sessionUpdate":"tool_call",
                            "toolCallId":tc,"title":title,"kind":"read",
                            "status":"completed",
                            "rawInput":{"path":"README.md"},
                            "content":[{"type":"content","content":
                                {"type":"text","text":"contents\n"}}]}),
                        );
                    }
                    thought(&mut out, "Results in; now verify sequentially.");
                    update(
                        &mut out,
                        &session,
                        json!({"sessionUpdate":"tool_call",
                        "toolCallId":"tc-p4","title":"Viewing delta.md",
                        "kind":"read","status":"completed",
                        "rawInput":{"path":"README.md"},
                        "content":[{"type":"content","content":
                            {"type":"text","text":"delta\n"}}]}),
                    );
                    chunk(&mut out, &session, "Parallel batch complete.");
                }
                let streaming = text.contains("stream");
                if streaming {
                    // A1: slow stream so a client can reload/disconnect
                    // mid-run and reattach via runId+eventCursor.
                    chunk(&mut out, &session, "Stream part one. ");
                    std::thread::sleep(std::time::Duration::from_millis(3000));
                    update(
                        &mut out,
                        &session,
                        json!({"sessionUpdate":"tool_call",
                        "toolCallId":"tc-stream","title":"Stream step","kind":"read",
                        "status":"completed","rawInput":{"path":"README.md"},
                        "content":[{"type":"content","content":{"type":"text",
                            "text":"streamed\n"}}]}),
                    );
                    std::thread::sleep(std::time::Duration::from_millis(2500));
                    chunk(&mut out, &session, "Stream part two.");
                } else if text.contains("recommend") {
                    update(
                        &mut out,
                        &session,
                        json!({"sessionUpdate":"prompt_suggestions_update",
                        "suggestions":[
                            {"title":"Run the test suite","prompt":"Run the tests",
                             "description":"Verify the workspace before changing it.",
                             "confidence":"high"},
                            {"title":"Summarize the workspace","prompt":"Summarize this workspace",
                             "confidence":"medium"}]}),
                    );
                    chunk(&mut out, &session, "Here is what I recommend next.");
                } else if text.contains("artifact") {
                    update(
                        &mut out,
                        &session,
                        json!({"sessionUpdate":"tool_call","toolCallId":"tc-art",
                        "title":"Write summary.md","kind":"edit","status":"pending",
                        "rawInput":{"path":"summary.md"}}),
                    );
                    update(
                        &mut out,
                        &session,
                        json!({"sessionUpdate":"tool_call_update","toolCallId":"tc-art",
                        "status":"completed",
                        "content":[{"type":"diff","path":"summary.md",
                            "oldText":null,
                            "newText":"# Workspace summary\n\nGenerated by the fake agent.\n"}]}),
                    );
                    chunk(&mut out, &session, "Wrote summary.md.");
                } else if text.contains("question") {
                    // ACP elicitation/create: single enum property =
                    // Option list; "question flow" adds a second step.
                    let flow = text.contains("flow");
                    let mut props = serde_json::Map::new();
                    props.insert(
                        "scope".into(),
                        json!({"type":"string",
                        "title":"Which scope should I use?",
                        "oneOf":[
                            {"const":"workspace","title":"Whole workspace",
                             "description":"Scan every file"},
                            {"const":"changed","title":"Changed files only",
                             "description":"Faster, git diff scope"}]}),
                    );
                    if flow {
                        props.insert(
                            "format".into(),
                            json!({"type":"string",
                            "title":"Output format?",
                            "oneOf":[
                                {"const":"brief","title":"Brief"},
                                {"const":"detailed","title":"Detailed"}]}),
                        );
                    }
                    send(
                        &mut out,
                        &json!({"jsonrpc":"2.0","id":"elic-1",
                        "method":"elicitation/create",
                        "params":{"mode":"form","sessionId":session,
                            "message":"Before I start, one question:",
                            "requestedSchema":{"type":"object",
                                "properties":props,
                                "required":["scope"]}}}),
                    );
                    let mut answer = "cancelled".to_string();
                    for resp_line in lines.by_ref() {
                        let Ok(resp_line) = resp_line else { break };
                        if let Ok(resp) = serde_json::from_str::<Value>(&resp_line) {
                            if resp["id"] == "elic-1" {
                                answer = format!(
                                    "{}:{}",
                                    resp["result"]["action"].as_str().unwrap_or("?"),
                                    resp["result"]["content"]
                                );
                                break;
                            }
                        }
                    }
                    chunk(
                        &mut out,
                        &session,
                        &format!("Thanks — proceeding with {answer}."),
                    );
                }
                // A7: "subagent permission" — the child session, not
                // the main one, raises the permission request.
                let subagent_perm = text.contains("subagent");
                if subagent_perm {
                    update(
                        &mut out,
                        &session,
                        json!({"sessionUpdate":"subagent_update",
                        "sessionId":"fake-child-1","title":"Research helper",
                        "description":"Reads files in parallel",
                        "state":{"status":"working"}}),
                    );
                    update(
                        &mut out,
                        &session,
                        json!({"sessionUpdate":"session_message",
                        "messageId":"child-msg-1",
                        "senderSessionId":"fake-child-1",
                        "content":[{"type":"text",
                            "text":"Child: need permission to run a command."}]}),
                    );
                }
                let outside = text.contains("outside");
                if outside {
                    // Copilot-like: reading outside trusted directories
                    // needs permission; unknown optionId in the response
                    // is a host-policy rejection (the LI bug).
                    update(
                        &mut out,
                        &session,
                        json!({"sessionUpdate":"tool_call",
                        "toolCallId":"tc-1","title":"Access paths outside trusted directories",
                        "kind":"read","status":"pending",
                        "locations":[{"path": format!("{session_cwd}/outside.txt")}],
                        "rawInput":{"path": format!("{session_cwd}/outside.txt")}}),
                    );
                } else if text.contains("permission") {
                    // C6: "diff permission" carries per-file ACP diff
                    // content on the tool call the approval gates.
                    let tc = if text.contains("diff") {
                        diff_tool_call()
                    } else {
                        json!({"toolCallId":"tc-1","title":"Run shell command","kind":"execute",
                            "status":"pending","rawInput":{"command":"echo hello"}})
                    };
                    let mut upd = json!({"sessionUpdate":"tool_call"});
                    for (k, v) in tc.as_object().unwrap() {
                        upd[k] = v.clone();
                    }
                    update(&mut out, &session, upd);
                }
                if parallel
                    || streaming
                    || text.contains("question")
                    || text.contains("recommend")
                    || text.contains("artifact")
                {
                    // handled above
                } else if frontend_result {
                    // C2: result returned from the host page.
                    chunk(
                        &mut out,
                        &session,
                        &format!("Frontend tool result received: {text}"),
                    );
                } else if frontend_call {
                    // C2: call the host tool through the MCP server
                    // from session/new, mid-prompt, like a real agent.
                    frontend_counter += 1;
                    let tc = format!("tc-frontend-{frontend_counter}");
                    let want_set = text.contains("set");
                    let server = mcp_servers
                        .iter()
                        .find(|s| s["name"] == "raxor-frontend")
                        .cloned();
                    match server {
                        None => chunk(
                            &mut out,
                            &session,
                            "No frontend MCP server was passed in session/new.",
                        ),
                        Some(server) => {
                            // Name unknown until tools/list; the
                            // pending update uses the expected host
                            // tool name, completion carries the real one.
                            let provisional = if want_set {
                                "set_host_value"
                            } else {
                                "get_host_value"
                            };
                            update(
                                &mut out,
                                &session,
                                json!({"sessionUpdate":"tool_call",
                                "toolCallId":tc,
                                "name":provisional,
                                "title":provisional,"kind":"other","status":"pending",
                                "rawInput": if want_set {
                                    json!({"value":"host-set-by-agent"})
                                } else { json!({}) }}),
                            );
                            match call_frontend_mcp(&server, want_set) {
                                Ok((name, result_text, is_error)) => {
                                    update(
                                        &mut out,
                                        &session,
                                        json!({"sessionUpdate":"tool_call_update",
                                        "toolCallId":tc,
                                        "status": if is_error {"failed"} else {"completed"},
                                        "content":[{"type":"content","content":
                                            {"type":"text","text":result_text}}]}),
                                    );
                                    chunk(
                                        &mut out,
                                        &session,
                                        &format!(
                                            "Frontend tool result received: {name} {result_text}"
                                        ),
                                    );
                                }
                                Err(e) => {
                                    update(
                                        &mut out,
                                        &session,
                                        json!({"sessionUpdate":"tool_call_update",
                                        "toolCallId":tc,"status":"failed",
                                        "content":[{"type":"content","content":
                                            {"type":"text","text":e}}]}),
                                    );
                                    chunk(
                                        &mut out,
                                        &session,
                                        &format!("Frontend tool call failed: {e}"),
                                    );
                                }
                            }
                        }
                    }
                } else if text.contains("granted calls") {
                    // Live/reload parity fixture (LI 2026-12-29):
                    // 8 shell calls, each gated by request_permission
                    // for the same command, so a prior Always-Allow
                    // grant auto-grants every one and the server
                    // emits an auto_granted note per call. Live the
                    // notes must fold into the tool group badge;
                    // after reload the persisted interleaved parts
                    // must render the identical group.
                    for i in 0..8 {
                        let tc = format!("tc-grant-{i}");
                        update(
                            &mut out,
                            &session,
                            json!({"sessionUpdate":"tool_call",
                            "toolCallId":tc,"title":"bash","kind":"execute",
                            "status":"pending",
                            "rawInput":{"command":"echo hello"}}),
                        );
                        send(
                            &mut out,
                            &json!({"jsonrpc":"2.0","id":format!("perm-grant-{i}"),
                            "method":"session/request_permission",
                            "params":{"sessionId":session,
                                "toolCall":{"toolCallId":tc,"title":"bash",
                                    "kind":"execute","status":"pending",
                                    "rawInput":{"command":"echo hello"}},
                                "options":[
                                    {"optionId":"allow_once","name":"Allow once","kind":"allow_once"},
                                    {"optionId":"allow_always","name":"Always allow","kind":"allow_always"},
                                    {"optionId":"reject_once","name":"Reject","kind":"reject_once"}]}}),
                        );
                        let mut approved = false;
                        for resp_line in lines.by_ref() {
                            let Ok(resp_line) = resp_line else { break };
                            if let Ok(resp) = serde_json::from_str::<Value>(&resp_line) {
                                if resp["id"] == format!("perm-grant-{i}") {
                                    approved = resp["result"]["outcome"]["optionId"]
                                        .as_str()
                                        .is_some_and(|o| o.starts_with("allow"));
                                    break;
                                }
                            }
                        }
                        update(
                            &mut out,
                            &session,
                            json!({"sessionUpdate":"tool_call_update",
                            "toolCallId":tc,
                            "status": if approved {"completed"} else {"failed"},
                            "content":[{"type":"content","content":
                                {"type":"text","text":"hello\n"}}]}),
                        );
                    }
                    chunk(&mut out, &session, "Granted calls finished.");
                } else if text.contains("permission") || outside {
                    // Ask permission and block for the client's response.
                    send(
                        &mut out,
                        &json!({"jsonrpc":"2.0","id":"perm-1",
                        "method":"session/request_permission",
                        "params":{"sessionId": if subagent_perm { "fake-child-1".to_string() } else { session.clone() },
                            "toolCall": if outside {
                                json!({"toolCallId":"tc-1",
                                    "title":"Access paths outside trusted directories",
                                    "kind":"read","status":"pending",
                                    "locations":[{"path": format!("{session_cwd}/outside.txt")}],
                                    "rawInput":{"path": format!("{session_cwd}/outside.txt")}})
                            } else if text.contains("diff") {
                                diff_tool_call()
                            } else {
                                json!({"toolCallId":"tc-1","title":"Run shell command","kind":"execute",
                                    "status":"pending","rawInput":{"command":"echo hello"}})
                            },
                            "options":[
                                {"optionId":"allow_once","name":"Allow once","kind":"allow_once"},
                                {"optionId":"allow_always","name":"Always allow","kind":"allow_always"},
                                {"optionId":"reject_once","name":"Reject","kind":"reject_once"}]}}),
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
                    if text.contains("slow") {
                        // Continuation slower than the old 1.5s idle
                        // break in drive_resume: approval must still
                        // deliver the summary without a rerun.
                        std::thread::sleep(std::time::Duration::from_millis(2600));
                    }
                    update(
                        &mut out,
                        &session,
                        json!({"sessionUpdate":"tool_call_update",
                        "toolCallId":"tc-1","status": if approved {"completed"} else {"failed"},
                        "content":[{"type":"content","content":{"type":"text",
                            "text": if approved {
                                if outside { "outside file contents\n" } else { "hello\n" }
                            } else if outside {
                                "{\"message\":\"Permission denied by host policy. Use an action permitted by the host policy, or ask the policy administrator to change it.\",\"code\":\"rejected\"}"
                            } else { "denied" }}}]}),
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
                } else if text.contains("many tools") {
                    // ToolGroup fixture (LI 2026-12-29): 24 consecutive
                    // calls fold into one drawer; sub-agents fold as a
                    // TaskGroup; the generative table stays standalone.
                    for i in 1..=3 {
                        update(
                            &mut out,
                            &session,
                            json!({"sessionUpdate":"subagent_update",
                            "sessionId":format!("fake-many-{i}"),
                            "title":format!("Helper {i}"),
                            "description":"Parallel scan",
                            "state":{"status":"completed"}}),
                        );
                    }
                    let names = [
                        "fetch_user_db_v2",
                        "grep",
                        "read",
                        "bash",
                        "glob",
                        "edit",
                        "validate_schema",
                        "search",
                    ];
                    for i in 0..24 {
                        let name = names[i % names.len()];
                        update(
                            &mut out,
                            &session,
                            json!({"sessionUpdate":"tool_call",
                            "toolCallId":format!("tc-many-{i}"),
                            "name":name,"title":name,
                            "kind": if name == "bash" { "execute" }
                                else if name == "edit" { "edit" }
                                else if name == "grep" || name == "search" { "search" }
                                else { "read" },
                            "status":"completed",
                            "rawInput":{"path":format!("src/file-{i}.rs"),
                                "command":format!("check {i}"),
                                "query":format!("symbol-{i}")},
                            "content":[{"type":"content","content":
                                {"type":"text","text":format!("result {i}\n")}}]}),
                        );
                    }
                    update(
                        &mut out,
                        &session,
                        json!({"sessionUpdate":"raxor_data_part",
                        "name":"raxor.generative",
                        "data":{"version":1,"kind":"table",
                            "title":"Standalone result",
                            "columns":["Metric","Value"],
                            "rows":[["Files scanned",24],["Failures",0]]}}),
                    );
                    chunk(&mut out, &session, "Many tools finished.");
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
                } else if text.contains("malformed sources") {
                    // B8: malformed raxor.sources (no title, javascript:
                    // URL) must degrade to state-only, never render.
                    update(
                        &mut out,
                        &session,
                        json!({"sessionUpdate":"raxor_data_part",
                        "name":"raxor.sources",
                        "data":{"version":1,"sources":[
                            {"url":"javascript:alert(1)"}]}}),
                    );
                    chunk(&mut out, &session, "Malformed sources sent.");
                } else if text.contains("sources sample") {
                    // B8: agent-produced raxor.sources data part; the
                    // text cites sources by 1-based position [1]/[2].
                    chunk(
                        &mut out,
                        &session,
                        "The protocol is specified [1] and summarized [2]. ",
                    );
                    update(
                        &mut out,
                        &session,
                        json!({"sessionUpdate":"raxor_data_part",
                        "name":"raxor.sources",
                        "data":{"version":1,"sources":[
                            {"title":"RAXOR protocol spec",
                             "url":"https://example.com/raxor-spec",
                             "publisher":"Example","publishedAt":"2026-12-24",
                             "snippet":"The wire contract."},
                            {"title":"RAXOR summary",
                             "url":"https://example.com/raxor-summary",
                             "publisher":"Example"}]}}),
                    );
                    chunk(&mut out, &session, "Sources attached.");
                } else if text.contains("mermaid sample") {
                    // LI 2026-12-25 exact Copilot shape: Mermaid
                    // xychart fenced block instead of a data part.
                    chunk(&mut out, &session,
                        "Here's a quick sample chart in Mermaid:\n\n```mermaid\nxychart-beta\n    title \"Monthly Samples\"\n    x-axis [\"Jan\", \"Feb\", \"Mar\", \"Apr\", \"May\"]\n    y-axis \"Count\" 0 --> 100\n    bar [32, 54, 41, 78, 63]\n```");
                } else if text.contains("markdown table") {
                    // LI 2026-12-25 Copilot table (GFM).
                    chunk(&mut out, &session,
                        "Here's a simple Markdown table sample:\n\n| Item | Qty | Price |\n| --- | ---: | ---: |\n| Apples | 12 | $1.50 |\n| Bananas | 6 | $0.75 |\n| Cherries | 20 | $3.00 |\n| Total | 38 | $84.00 |");
                } else if text.contains("inline table") {
                    // Same table collapsed onto one line, as pasted
                    // agent output sometimes arrives.
                    chunk(&mut out, &session,
                        "| Item | Qty | Price | | --- | ---: | ---: | | Apples | 12 | $1.50 | | Bananas | 6 | $0.75 |");
                } else if text.contains("invalid chart") {
                    // C3: unknown generative kind must degrade to
                    // state-only (allowlist: table/spec-sheet/bar-chart).
                    update(
                        &mut out,
                        &session,
                        json!({"sessionUpdate":"raxor_data_part",
                        "name":"raxor.generative",
                        "data":{"version":1,"kind":"pie-chart",
                        "series":[{"label":"a","value":1}]}}),
                    );
                    chunk(&mut out, &session, "Invalid chart sent.");
                } else if text.contains("chart sample") {
                    // C3: allowlisted bar-chart producer part.
                    chunk(&mut out, &session, "Runs per day: ");
                    update(
                        &mut out,
                        &session,
                        json!({"sessionUpdate":"raxor_data_part",
                        "name":"raxor.generative",
                        "data":{"version":1,"kind":"bar-chart",
                        "title":"Runs per day","unit":"runs",
                        "series":[{"label":"Mon","value":3},
                                  {"label":"Tue","value":7},
                                  {"label":"Wed","value":5}]}}),
                    );
                    chunk(&mut out, &session, "Chart attached.");
                } else if text.contains("table sample") {
                    update(
                        &mut out,
                        &session,
                        json!({"sessionUpdate":"raxor_data_part",
                        "name":"raxor.generative",
                        "data":{"version":1,"kind":"table",
                        "title":"Scores","columns":["Name","Score"],
                        "rows":[["alpha",1],["beta",2]]}}),
                    );
                    chunk(&mut out, &session, "Table attached.");
                } else if text.contains("guardrail") {
                    // C5: content-filter status arrives only as an
                    // agent notice with guardrail severity.
                    update(
                        &mut out,
                        &session,
                        json!({"sessionUpdate":"notice",
                        "severity":"guardrail",
                        "title":"Guardrail: part of the response was filtered",
                        "description":"The agent withheld filtered content."}),
                    );
                    chunk(&mut out, &session, "Guardrail notice shown.");
                } else if text.contains("speed formula") {
                    // LI 2026-12-25 exact Copilot shape: \[…\] display
                    // + \(…\) inline, in reasoning AND final text.
                    let formula = "Average speed:\n\n\\[ \\text{speed}=\\frac{\\Delta d}{\\Delta t} =\\frac{d_2-d_1}{t_2-t_1} \\]\n\nwhere \\(\\Delta d\\) is the change in distance and \\(\\Delta t\\) is the change in time.";
                    update(
                        &mut out,
                        &session,
                        json!({"sessionUpdate":"agent_thought_chunk",
                        "content":{"type":"text","text":formula}}),
                    );
                    chunk(&mut out, &session, formula);
                } else if text.contains("math sample") {
                    // B3: inline + block math, currency that must not
                    // become math, raw HTML that must stay sanitized.
                    chunk(&mut out, &session,
                        "Inline $E = mc^2$ done.\n\n$$\\int_0^1 x^2 \\, dx = \\frac{1}{3}$$\n\nCosts $5 and $10 total. <script>alert(1)</script><img src=x onerror=alert(2)>");
                } else if text.contains("code sample") {
                    // B2: fenced code (known + unknown language).
                    chunk(&mut out, &session,
                        "Here:\n\n```rust\nfn main() { let answer = 42; println!(\"{answer}\"); }\n```\n\n```nosuchlang\nplain fallback text\n```");
                } else {
                    chunk(&mut out, &session, &format!("You said: {text}"));
                }
                send(&mut out, &result(&id, json!({"stopReason":"end_turn"})));
            }
            "session/set_mode" => {
                let session = msg["params"]["sessionId"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();
                current_mode = msg["params"]["modeId"]
                    .as_str()
                    .unwrap_or("agent")
                    .to_string();
                update(
                    &mut out,
                    &session,
                    json!({"sessionUpdate":"current_mode_update",
                    "currentModeId": current_mode}),
                );
                update(
                    &mut out,
                    &session,
                    json!({"sessionUpdate":"config_option_update",
                    "configOptions": config_options(&model, &current_mode, &permissions, &effort, include_effort)}),
                );
                send(&mut out, &result(&id, json!({})));
            }
            "session/set_config_option" => {
                let session = msg["params"]["sessionId"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();
                let value = msg["params"]["value"].as_str().unwrap_or("").to_string();
                match msg["params"]["configId"].as_str() {
                    Some("model") => model = value,
                    Some("permissions") => permissions = value,
                    Some("effort") => effort = value,
                    Some("mode") => current_mode = value,
                    _ => {}
                }
                let options =
                    config_options(&model, &current_mode, &permissions, &effort, include_effort);
                update(
                    &mut out,
                    &session,
                    json!({"sessionUpdate":"config_option_update",
                    "configOptions": options}),
                );
                send(&mut out, &result(&id, json!({"configOptions": options})));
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
