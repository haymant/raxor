//! ACP client (stdio; remote transports in `remote.rs`) + ACP→AG-UI bridge.
//! Semantics: new runId starts a run; same runId + eventCursor attaches/
//! replays only; approval continuation is a new run with `resume` validated
//! against the durable REST decision. Approval records persist before the
//! interrupt event. Every AG-UI event persists in workflow_events with a
//! monotonic per-run sequence; SSE `id:` carries the opaque cursor.
use crate::auth::AuthIdentity;
use crate::db::{execute, fetch_all, fetch_one};
use crate::routes::{bad, err, not_found, ApiError, ApiResult};
use crate::AppState;
use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    Json,
};
use raxor_core::{new_id, now_rfc3339};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{broadcast, mpsc, oneshot, Mutex};

/// Wave A3 user-title-wins: an ACP `session_info_update` title fills
/// only unset/agent-owned conversation titles. A user rename (REST
/// PATCH, `title_source='user'`) is never clobbered by the agent.
pub async fn apply_agent_title(pool: &crate::db::Db, conversation_id: &str, title: &str) {
    if title.is_empty() {
        return;
    }
    let _ = execute(
        pool,
        "UPDATE conversations SET title=?, title_source='agent', updated_at=? \
         WHERE id=? AND (title_source IS NULL OR title_source='agent')",
        &[json!(title), json!(now_rfc3339()), json!(conversation_id)],
    )
    .await;
}

/// Wave C1 message edit / branching. The original branch is "main";
/// editing a user message forks a new branch_id whose first message's
/// parent is the original's parent (the original + descendants are
/// retained untouched). Legacy NULL branch_id reads as "main".
pub const MAIN_BRANCH: &str = "main";

pub fn branch_of(row: &Value) -> String {
    row["branch_id"]
        .as_str()
        .filter(|b| !b.is_empty())
        .unwrap_or(MAIN_BRANCH)
        .to_string()
}

/// Valid client-supplied branch id (uuid or short token).
pub fn valid_branch_id(b: &str) -> bool {
    !b.is_empty()
        && b.len() <= 128
        && b.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Ancestor path (root..=message) following parent_message_id, with
/// legacy rows (NULL parent) chained by sequence order. Bounded and
/// cycle-safe; unknown id yields an empty path.
pub fn branch_path(rows: &[Value], message_id: &str) -> Vec<Value> {
    let by_id: HashMap<&str, &Value> = rows
        .iter()
        .filter_map(|r| r["id"].as_str().map(|id| (id, r)))
        .collect();
    let mut sorted: Vec<&Value> = rows.iter().collect();
    sorted.sort_by_key(|r| r["sequence"].as_i64().unwrap_or(0));
    let legacy_parent = |row: &Value| -> Option<String> {
        if let Some(p) = row["parent_message_id"].as_str().filter(|x| !x.is_empty()) {
            return Some(p.to_string());
        }
        // Legacy linear history: parent is the previous sequence row,
        // but only when this row predates branching (NULL branch).
        if row["branch_id"].as_str().is_some() {
            return None;
        }
        let seq = row["sequence"].as_i64().unwrap_or(0);
        sorted
            .iter()
            .rev()
            .find(|r| r["sequence"].as_i64().unwrap_or(0) < seq)
            .and_then(|r| r["id"].as_str().map(str::to_string))
    };
    let mut path = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut cur = by_id.get(message_id).copied();
    while let Some(row) = cur {
        let id = row["id"].as_str().unwrap_or("");
        if !seen.insert(id.to_string()) || path.len() > 500 {
            break;
        }
        path.push(row.clone());
        cur = legacy_parent(row).and_then(|pid| by_id.get(pid.as_str()).copied());
    }
    path.reverse();
    path
}

/// Labelled branch-history seed for a fresh ACP session (agent does
/// not support session/load|resume, or reattach failed). Ancestors
/// only — never the edited-away original or its descendants. This is
/// a text summary, not a faithful replay: tool calls/results and
/// reasoning collapse to their persisted text, attachments to their
/// reference text, and the agent's own hidden state does not carry.
pub fn branch_seed_text(branch_id: &str, edited_from: Option<&str>, ancestors: &[Value]) -> String {
    let mut out = format!(
        "[raxor branch seed] New ACP session for conversation branch          {branch_id}{}. The agent does not support session/load or          session/resume for this fork (or reattach failed), so the          branch history below is seeded as labelled text. It is a          summary of persisted messages, not the original session:          tool internals, reasoning and hidden agent state do not          carry over. Continue from this history; the next user          message is the edited prompt.\n",
        edited_from
            .map(|id| format!(", forked by editing message {id}"))
            .unwrap_or_default()
    );
    // Keep the most recent history within budget: the latest
    // task state matters more than the opening messages.
    let mut lines: Vec<String> = ancestors
        .iter()
        .filter_map(|row| {
            let role = row["role"].as_str().unwrap_or("message");
            let text = row["content_json"]["text"].as_str().unwrap_or("");
            if text.trim().is_empty() {
                None
            } else {
                Some(format!("{role}: {}\n", text.trim()))
            }
        })
        .collect();
    let mut total: usize = lines.iter().map(|l| l.len()).sum();
    let mut dropped = 0;
    while total > 12_000 && lines.len() > 1 {
        total -= lines.remove(0).len();
        dropped += 1;
    }
    if dropped > 0 {
        out.push_str(&format!("[{dropped} earlier messages omitted]\n"));
    }
    for line in lines {
        out.push_str(&line);
    }
    out.push_str("[/raxor branch seed]");
    out
}

/// Human label for how a branch run's ACP session was established.
pub fn branch_session_label(mode: &str) -> &'static str {
    match mode {
        "resumed" => "branch · ACP session resumed from source session                       (agent context may include the original branch                       beyond the fork point; ACP resume has no                       fork-point parameter)",
        "loaded" => "branch · ACP session loaded from source session                      (agent context may include the original branch                      beyond the fork point; ACP load has no                      fork-point parameter)",
        "seeded-history" => "branch · new ACP session seeded with                              labelled branch history (summary, not                              the original session)",
        _ => "branch",
    }
}

/// Wave B6 record-only usage ledger: fold one ACP `usage_update`
/// into `usage_events`, exactly as reported (used/size/cost; no
/// pricing table, cost is never derived). Idempotent fold: replaying
/// the run's latest reported triple inserts nothing (the INSERT's
/// NOT EXISTS guard compares against the run's newest row), while a
/// changed triple — or the same triple again after a different one —
/// is a new ledger row. Returns rows inserted (0 = duplicate fold).
pub async fn record_usage_event(
    pool: &crate::db::Db,
    run_id: &str,
    conversation_id: &str,
    session_record_id: &str,
    upd: &Value,
) -> u64 {
    if upd["sessionUpdate"] != "usage_update" {
        return 0;
    }
    let used = upd["used"].as_i64();
    let size = upd["size"].as_i64();
    let cost_amount = upd["cost"]["amount"].as_f64();
    let cost_currency = upd["cost"]["currency"].as_str().map(str::to_string);
    if used.is_none() && size.is_none() && cost_amount.is_none() {
        return 0; // nothing reported; never fabricate a row
    }
    let reported = json!({
        "used": upd["used"], "size": upd["size"], "cost": upd["cost"],
    });
    let dedupe_key = raxor_core::sha256_hex(reported.to_string().as_bytes());
    let event_id = new_id();
    let inserted = execute(
        pool,
        "INSERT INTO usage_events (id,seq,run_id,conversation_id,session_id,\
         used,size,cost_amount,cost_currency,reported_json,dedupe_key,created_at) \
         SELECT ?, (SELECT COALESCE(MAX(seq),0)+1 FROM usage_events), \
         ?,?,?,?,?,?,?,?,?,? \
         WHERE NOT EXISTS (SELECT 1 FROM usage_events WHERE run_id=? \
           AND dedupe_key=? \
           AND seq=(SELECT MAX(seq) FROM usage_events WHERE run_id=?))",
        &[
            json!(event_id.clone()),
            json!(run_id),
            json!(conversation_id),
            json!(session_record_id),
            used.map(|v| json!(v)).unwrap_or(Value::Null),
            size.map(|v| json!(v)).unwrap_or(Value::Null),
            cost_amount.map(|v| json!(v)).unwrap_or(Value::Null),
            cost_currency
                .clone()
                .map(|v| json!(v))
                .unwrap_or(Value::Null),
            json!(reported.to_string()),
            json!(dedupe_key.clone()),
            json!(now_rfc3339()),
            json!(run_id),
            json!(dedupe_key),
            json!(run_id),
        ],
    )
    .await
    .unwrap_or(0);
    if inserted > 0 {
        // Wave R3: normalized snapshot record linked to the task /
        // workflow run / template behind this provider run. ACP
        // usage_update is context occupancy + cumulative cost — a
        // snapshot, never summed as a per-request delta, and input/
        // output counts stay unknown (None), not invented.
        let links = fetch_one(
            pool,
            "SELECT r.task_id, r.workflow_run_id, wr.workflow_template_id, \
             COALESCE(c.created_by_key_id, c.owner_id) AS owner_id, \
             p.agent_id, p.model_id \
             FROM runs r \
             LEFT JOIN workflow_runs wr ON wr.id = r.workflow_run_id \
             LEFT JOIN conversations c ON c.id = r.conversation_id \
             LEFT JOIN profiles p ON p.id = r.profile_id \
               AND p.revision = r.profile_revision \
             WHERE r.id = ?",
            &[json!(run_id)],
        )
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| json!({}));
        let seq = fetch_one(
            pool,
            "SELECT seq FROM usage_events WHERE id = ?",
            &[json!(event_id.clone())],
        )
        .await
        .ok()
        .flatten()
        .and_then(|r| r["seq"].as_i64())
        .unwrap_or(0);
        let record = raxor_execution::UsageRecord {
            task_id: links["task_id"].as_str().map(str::to_string),
            run_id: Some(run_id.to_string()),
            workflow_run_id: links["workflow_run_id"].as_str().map(str::to_string),
            workflow_template_id: links["workflow_template_id"].as_str().map(str::to_string),
            conversation_id: Some(conversation_id.to_string()),
            request_order: seq.max(0) as u64,
            timestamp_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0),
            provider_id: links["agent_id"].as_str().map(str::to_string),
            model: links["model_id"].as_str().map(str::to_string),
            api: Some("acp".into()),
            context_used_tokens: used.filter(|n| *n >= 0).map(|n| n as u64),
            context_size_tokens: size.filter(|n| *n >= 0).map(|n| n as u64),
            cost_amount,
            cost_currency: cost_currency.clone(),
            semantics: raxor_execution::UsageSemantics::Snapshot,
            accounting_source: raxor_execution::AccountingSource::ProviderReported,
            ..raxor_execution::UsageRecord::new(format!("acp-snapshot:{event_id}"))
        };
        let _ = crate::telemetry::record_usage(pool, links["owner_id"].as_str(), record).await;
    }
    inserted
}

pub fn make_cursor(sequence: i64) -> String {
    format!("seq:{sequence}")
}
pub fn parse_cursor(cursor: &str) -> Option<i64> {
    cursor.strip_prefix("seq:")?.parse().ok()
}

pub struct AcpHandle {
    pub writer: mpsc::Sender<String>,
    pending: Mutex<HashMap<String, oneshot::Sender<Value>>>,
    pub events: broadcast::Sender<Value>,
    next_id: AtomicI64,
    pub acp_session_id: Mutex<Option<String>>,
    pub capabilities: Mutex<Value>,
    /// Latest folded ACP session state ({plan, acp:{...}}), accumulated
    /// from every session/update (incl. outside a prompt run, e.g. right
    /// after session/new) plus session/new modes/configOptions. Seeded
    /// into each run's STATE_SNAPSHOT so commands/mode/usage/plan survive
    /// across runs instead of resetting to {}.
    pub session_state: Mutex<Value>,
    /// (pool, session_record_id, conversation_id) once ensure_session
    /// binds this handle: every fold then persists to
    /// acp_sessions.state_json (and session_info titles to
    /// conversations) so reload/restart restores title/usage/commands/
    /// mode/config/plan/notices.
    persist: Mutex<Option<(crate::db::Db, String, String)>>,
    /// cwd this ACP session was created with (session/new). A workspace
    /// rebind changes the desired cwd; a handle whose cwd differs must
    /// never serve another run (LI 2026-12-24).
    pub cwd: Mutex<Option<String>>,
    /// E9: initialize negotiation record (requested/negotiated version,
    /// v2-preview flag, load/resume advertisement, session setup path
    /// actually taken). Mirrored into folded state `acp.negotiation`
    /// so it persists in acp_sessions.state_json across restarts.
    pub negotiation: Mutex<Value>,
    /// Local ACP subprocess pid for stdio agents (Wave R4
    /// child_pid_tree sampling); `None` for remote agents, whose
    /// process metrics stay unknown.
    pub child_pid: Mutex<Option<u32>>,
}

impl AcpHandle {
    pub fn new(writer: mpsc::Sender<String>) -> Arc<Self> {
        let (events, _) = broadcast::channel(512);
        Arc::new(Self {
            writer,
            pending: Mutex::new(HashMap::new()),
            events,
            next_id: AtomicI64::new(1),
            acp_session_id: Mutex::new(None),
            capabilities: Mutex::new(json!({})),
            session_state: Mutex::new(json!({"plan": [], "acp": {}})),
            persist: Mutex::new(None),
            cwd: Mutex::new(None),
            negotiation: Mutex::new(json!({})),
            child_pid: Mutex::new(None),
        })
    }
    pub async fn bind_persistence(
        &self,
        pool: crate::db::Db,
        session_record_id: String,
        conversation_id: String,
        persisted_state: Value,
    ) {
        if persisted_state.is_object() && !persisted_state.as_object().unwrap().is_empty() {
            *self.session_state.lock().await = persisted_state;
        }
        *self.persist.lock().await = Some((pool, session_record_id, conversation_id));
    }
    /// Write folded state (+ session_info title) to the DB. Best-effort.
    pub async fn persist_state(&self) {
        let ctx = self.persist.lock().await.clone();
        let Some((pool, session_record_id, conversation_id)) = ctx else {
            return;
        };
        let state = self.session_state.lock().await.clone();
        let _ = execute(
            &pool,
            "UPDATE acp_sessions SET state_json=?, updated_at=? WHERE id=?",
            &[
                json!(state.to_string()),
                json!(now_rfc3339()),
                json!(session_record_id),
            ],
        )
        .await;
        if let Some(title) = state["acp"]["sessionInfo"]["title"]
            .as_str()
            .filter(|t| !t.is_empty())
        {
            apply_agent_title(&pool, &conversation_id, title).await;
        }
    }
    pub async fn ingest(&self, line: &str) {
        let Ok(msg) = serde_json::from_str::<Value>(line) else {
            return;
        };
        if msg.is_array() {
            let _ = self.writer.send(
                json!({"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"batch requests not supported"}})
                    .to_string(),
            ).await;
            return;
        }
        let has_method = msg.get("method").is_some();
        if !has_method {
            if let Some(id) = msg.get("id").cloned() {
                if let Some(tx) = self.pending.lock().await.remove(&id.to_string()) {
                    let _ = tx.send(msg);
                    return;
                }
            }
        }
        if msg["method"] == "session/update" {
            {
                let mut state = self.session_state.lock().await;
                fold_session_update(&mut state, &msg["params"]["update"]);
            }
            self.persist_state().await;
        }
        let _ = self.events.send(msg);
    }
    pub async fn request(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id.to_string(), tx);
        self.writer
            .send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}).to_string())
            .await
            .map_err(|_| anyhow::anyhow!("ACP transport closed"))?;
        let resp = tokio::time::timeout(std::time::Duration::from_secs(180), rx)
            .await
            .map_err(|_| anyhow::anyhow!("ACP request {method} timed out"))?
            .map_err(|_| anyhow::anyhow!("ACP transport closed"))?;
        if let Some(e) = resp.get("error") {
            anyhow::bail!("ACP {method} error: {e}");
        }
        Ok(resp["result"].clone())
    }
    pub async fn notify(&self, method: &str, params: Value) {
        let _ = self
            .writer
            .send(json!({"jsonrpc":"2.0","method":method,"params":params}).to_string())
            .await;
    }
    pub async fn respond(&self, id: &Value, result: Value) {
        let _ = self
            .writer
            .send(json!({"jsonrpc":"2.0","id":id,"result":result}).to_string())
            .await;
    }
}

pub struct ParkedPermission {
    pub handle: Arc<AcpHandle>,
    pub request_id: Value,
    pub run_id: String,
    pub session_record_id: String,
    pub conversation_id: String,
    /// Assistant message the continuation must render into (same
    /// message, not a new one, after approval).
    pub message_id: String,
}

/// Unwrap nested ACP JSON-RPC errors into a readable sentence.
pub fn humanize_acp_error(raw: &str) -> String {
    let mut msg = raw.to_string();
    for _ in 0..3 {
        let Some(start) = msg.find('{') else { break };
        let Ok(v) = serde_json::from_str::<Value>(&msg[start..]) else {
            break;
        };
        let inner = v["message"].as_str().or_else(|| v["error"].as_str());
        match inner {
            Some(i) if i != msg => msg = i.to_string(),
            _ => break,
        }
    }
    if msg.contains("Directory path must be absolute") {
        return format!(
            "Agent session failed: workspace path must be absolute ({msg}). \
             Register an absolute workspace root or restart the server."
        );
    }
    msg
}

#[derive(Default)]
pub struct AcpRegistryInner {
    pub sessions: HashMap<String, Arc<AcpHandle>>,
    pub parked: HashMap<String, ParkedPermission>,
    pub parked_elicitations: HashMap<String, ParkedPermission>,
    pub run_sessions: HashMap<String, String>,
    /// session_record_id -> session/prompt completion, parked while a
    /// permission approval is outstanding so resume can wait for the
    /// agent to actually finish the same prompt (not an idle guess).
    pub prompt_done: HashMap<String, oneshot::Receiver<anyhow::Result<Value>>>,
}
pub type AcpRegistry = Arc<Mutex<AcpRegistryInner>>;

/// Resolve a bare agent command: sibling of current_exe first (cargo
/// target/debug layout), then PATH. `cargo run -p raxor-server` alone
/// does not put raxor-fake-agent on PATH.
pub fn resolve_agent_command(command: &str) -> String {
    resolve_agent_command_in(command, std::env::current_exe().ok().as_deref())
}

pub fn resolve_agent_command_in(command: &str, exe: Option<&std::path::Path>) -> String {
    if command.contains('/') {
        return command.to_string();
    }
    if let Some(dir) = exe.and_then(|e| e.parent()) {
        let sibling = dir.join(command);
        if sibling.is_file() {
            return sibling.to_string_lossy().to_string();
        }
        let exe_sibling = dir.join(format!("{command}.exe"));
        if exe_sibling.is_file() {
            return exe_sibling.to_string_lossy().to_string();
        }
    }
    command.to_string()
}

pub async fn spawn_stdio(
    command: &str,
    args: &[String],
    cwd: &str,
) -> anyhow::Result<Arc<AcpHandle>> {
    let resolved = resolve_agent_command(command);
    let mut child = tokio::process::Command::new(&resolved)
        .args(args)
        .current_dir(cwd)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .spawn()
        .map_err(|e| {
            let hint = if command == "raxor-fake-agent" {
                " — build it with: cargo build -p raxor-fake-agent (or set RAXOR_FAKE_AGENT_BIN)"
            } else {
                " — check the agent command is installed and on PATH"
            };
            anyhow::anyhow!("failed to spawn ACP agent '{command}': {e}{hint}")
        })?;
    let child_pid = child.id();
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, mut rx) = mpsc::channel::<String>(256);
    let handle = AcpHandle::new(tx);
    *handle.child_pid.lock().await = child_pid;
    tokio::spawn(async move {
        while let Some(line) = rx.recv().await {
            if stdin.write_all(line.as_bytes()).await.is_err()
                || stdin.write_all(b"\n").await.is_err()
                || stdin.flush().await.is_err()
            {
                break;
            }
        }
    });
    let h = handle.clone();
    tokio::spawn(async move {
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            h.ingest(&line).await;
        }
        let _ = child.wait().await;
    });
    Ok(handle)
}

/// Desired ACP cwd for a conversation: worktree root, else bound
/// workspace root, else lake dir. Canonicalized so grant/containment
/// comparisons and session-cwd equality are stable.
pub async fn desired_cwd(st: &AppState, conv: Option<&Value>) -> String {
    let mut cwd = st.cfg.lake_dir.to_string_lossy().to_string();
    if let Some(conv) = conv {
        if let Some(wt) = conv["primary_worktree_id"].as_str() {
            if let Ok(Some(row)) = fetch_one(
                &st.pool,
                "SELECT root_path FROM workspace_worktrees WHERE id = ?",
                &[json!(wt)],
            )
            .await
            {
                cwd = row["root_path"].as_str().unwrap_or(&cwd).to_string();
            }
        } else if let Some(ws) = conv["primary_workspace_id"].as_str() {
            if let Ok(Some(row)) = fetch_one(
                &st.pool,
                "SELECT root_path FROM workspaces WHERE id = ?",
                &[json!(ws)],
            )
            .await
            {
                cwd = row["root_path"].as_str().unwrap_or(&cwd).to_string();
            }
        }
    }
    crate::config::Config::absolutize(std::path::Path::new(&cwd))
        .to_string_lossy()
        .to_string()
}

/// Bind a workspace to a conversation (forwardedProps / acp-session
/// seed). Changing the workspace clears any worktree of the old one;
/// session supersede happens in resolve_session_record via cwd.
pub async fn bind_workspace(
    st: &AppState,
    conversation_id: &str,
    workspace_id: Option<&str>,
) -> anyhow::Result<()> {
    let Some(ws) = workspace_id.filter(|w| !w.is_empty()) else {
        return Ok(());
    };
    let exists = fetch_one(
        &st.pool,
        "SELECT id FROM workspaces WHERE id = ?",
        &[json!(ws)],
    )
    .await?;
    if exists.is_none() {
        anyhow::bail!("workspace {ws} not found — register it in the Workspace panel first");
    }
    let conv = fetch_one(
        &st.pool,
        "SELECT primary_workspace_id FROM conversations WHERE id = ?",
        &[json!(conversation_id)],
    )
    .await?;
    if conv
        .as_ref()
        .and_then(|c| c["primary_workspace_id"].as_str())
        != Some(ws)
    {
        execute(
            &st.pool,
            "UPDATE conversations SET primary_workspace_id=?, primary_worktree_id=NULL, updated_at=? WHERE id=?",
            &[json!(ws), json!(now_rfc3339()), json!(conversation_id)],
        )
        .await?;
    }
    Ok(())
}

/// Drop live handles + supersede session rows for a conversation, so
/// the next run/seed creates a fresh ACP session (e.g. after a
/// workspace/worktree rebind changes the cwd).
pub async fn invalidate_conversation_sessions(st: &AppState, conversation_id: &str) {
    let rows = fetch_all(
        &st.pool,
        "SELECT id FROM acp_sessions WHERE conversation_id=? AND status IN ('new','active')",
        &[json!(conversation_id)],
    )
    .await
    .unwrap_or_default();
    {
        let mut reg = st.acp.lock().await;
        for row in &rows {
            if let Some(id) = row["id"].as_str() {
                reg.sessions.remove(id);
            }
        }
    }
    let _ = execute(
        &st.pool,
        "UPDATE acp_sessions SET status='superseded', updated_at=? WHERE conversation_id=? AND status IN ('new','active')",
        &[json!(now_rfc3339()), json!(conversation_id)],
    )
    .await;
}

/// Pick (or create) the ACP session record for (conversation, agent,
/// branch) whose cwd matches the conversation's current workspace
/// binding. C1: each branch keeps its own session record, so
/// navigating back to the original branch reuses its session instead
/// of the fork's. A session seeded before the workspace was chosen
/// (UI seeds on connect, cwd=lake dir) is superseded, never reused —
/// that was the "workspace set to test3, agent ran in repo" bug.
/// For a fresh fork record, the source session's ACP id is carried
/// over as the reattach candidate: ensure_session resumes/loads it
/// only if the agent advertises that capability, otherwise it starts
/// session/new and the first prompt is seeded with labelled branch
/// history (seed_mode='pending' until then).
pub async fn resolve_session_record(
    st: &AppState,
    conversation_id: &str,
    agent_id: &str,
    branch_id: &str,
    forked_from_message_id: Option<&str>,
    source_branch_id: Option<&str>,
) -> anyhow::Result<String> {
    let conv = fetch_one(
        &st.pool,
        "SELECT * FROM conversations WHERE id = ?",
        &[json!(conversation_id)],
    )
    .await?;
    let cwd = desired_cwd(st, conv.as_ref()).await;
    let workspace_id = conv
        .as_ref()
        .and_then(|c| c["primary_workspace_id"].as_str())
        .map(|s| s.to_string());
    let sess = fetch_one(
        &st.pool,
        "SELECT * FROM acp_sessions WHERE conversation_id=? AND agent_id=? \
         AND (branch_id=? OR (?='main' AND branch_id IS NULL)) \
         AND status IN ('new','active') ORDER BY created_at DESC LIMIT 1",
        &[
            json!(conversation_id),
            json!(agent_id),
            json!(branch_id),
            json!(branch_id),
        ],
    )
    .await?;
    if let Some(s) = &sess {
        let recorded = s["cwd"].as_str();
        // Legacy rows (cwd NULL) predate tracking: trust them only when
        // no workspace is bound (cwd would be the lake dir anyway).
        let matches = match recorded {
            Some(c) => c == cwd,
            None => workspace_id.is_none(),
        };
        if matches {
            let id = s["id"].as_str().unwrap().to_string();
            let _ = execute(
                &st.pool,
                "UPDATE conversations SET active_session_id=?, \
                 active_branch_id=?, updated_at=? WHERE id=?",
                &[
                    json!(id),
                    json!(branch_id),
                    json!(now_rfc3339()),
                    json!(conversation_id),
                ],
            )
            .await;
            return Ok(id);
        }
        // Workspace changed since this session was created: supersede
        // it and fall through to a fresh session in the new cwd. The
        // conversation/history survive; only the ACP session restarts.
        let old_id = s["id"].as_str().unwrap_or("").to_string();
        st.acp.lock().await.sessions.remove(&old_id);
        execute(
            &st.pool,
            "UPDATE acp_sessions SET status='superseded', updated_at=? WHERE id=?",
            &[json!(now_rfc3339()), json!(old_id)],
        )
        .await?;
    }
    let id = new_id();
    let now = now_rfc3339();
    let transport = fetch_one(
        &st.pool,
        "SELECT transport FROM agents WHERE id=?",
        &[json!(agent_id)],
    )
    .await?
    .and_then(|a| a["transport"].as_str().map(|s| s.to_string()))
    .unwrap_or_else(|| "stdio".into());
    // Monotonic session state: the replacement session inherits the
    // folded state (title/usage/plan/commands/notices/subagents) of
    // the conversation's latest prior session, so a workspace rebind
    // or agent switch never blanks the mapped surfaces.
    let inherited = fetch_one(&st.pool,
        "SELECT state_json FROM acp_sessions WHERE conversation_id=? ORDER BY created_at DESC LIMIT 1",
        &[json!(conversation_id)]).await?
        .map(|r| r["state_json"].clone())
        .filter(|v| v.is_object())
        .unwrap_or_else(|| json!({}));
    // Reattach candidate: this branch's own prior ACP session, else
    // (fresh fork) the source branch's session. ensure_session gates
    // resume/load on advertised capabilities; without them the fork
    // starts new and is seeded (seed_mode stays 'pending').
    let prior_acp_id = {
        let own = fetch_one(
            &st.pool,
            "SELECT acp_session_id FROM acp_sessions WHERE conversation_id=? \
             AND agent_id=? AND (branch_id=? OR (?='main' AND branch_id IS NULL)) \
             AND acp_session_id IS NOT NULL ORDER BY created_at DESC LIMIT 1",
            &[
                json!(conversation_id),
                json!(agent_id),
                json!(branch_id),
                json!(branch_id),
            ],
        )
        .await?
        .and_then(|r| r["acp_session_id"].as_str().map(str::to_string));
        match own {
            Some(v) => Some(v),
            None if forked_from_message_id.is_some() => {
                let source = source_branch_id.unwrap_or(MAIN_BRANCH);
                fetch_one(
                    &st.pool,
                    "SELECT acp_session_id FROM acp_sessions WHERE conversation_id=? \
                     AND agent_id=? AND (branch_id=? OR (?='main' AND branch_id IS NULL)) \
                     AND acp_session_id IS NOT NULL ORDER BY created_at DESC LIMIT 1",
                    &[
                        json!(conversation_id),
                        json!(agent_id),
                        json!(source),
                        json!(source),
                    ],
                )
                .await?
                .and_then(|r| r["acp_session_id"].as_str().map(str::to_string))
            }
            None => None,
        }
    };
    // Profile/agent switch on main branch (LI 2026-12-30):
    // a fresh ACP session for a conversation that already has
    // history (e.g. Qwen LLM rounds, then Copilot) must seed
    // that history, or the new agent sees only "continue".
    let has_history = fetch_one(
        &st.pool,
        "SELECT COUNT(*) AS n FROM messages WHERE conversation_id=?",
        &[json!(conversation_id)],
    )
    .await
    .ok()
    .flatten()
    .and_then(|r| r["n"].as_i64())
    .unwrap_or(0)
        > 0;
    let seed_mode = if forked_from_message_id.is_some() || branch_id != MAIN_BRANCH || has_history {
        json!("pending")
    } else {
        Value::Null
    };
    execute(&st.pool,
        "INSERT INTO acp_sessions (id,conversation_id,agent_id,transport,status,cwd,workspace_id,state_json,branch_id,forked_from_message_id,seed_mode,acp_session_id,created_at,updated_at) VALUES (?,?,?,?, 'new',?,?,?,?,?,?,?,?,?)",
        &[json!(id), json!(conversation_id), json!(agent_id), json!(transport),
          json!(cwd), workspace_id.map(|w| json!(w)).unwrap_or(Value::Null),
          json!(inherited.to_string()), json!(branch_id),
          forked_from_message_id.map(|f| json!(f)).unwrap_or(Value::Null),
          seed_mode,
          prior_acp_id.map(|v| json!(v)).unwrap_or(Value::Null),
          json!(now), json!(now)]).await?;
    execute(
        &st.pool,
        "UPDATE conversations SET active_session_id=?, active_branch_id=?, updated_at=? WHERE id=?",
        &[
            json!(id),
            json!(branch_id),
            json!(now),
            json!(conversation_id),
        ],
    )
    .await?;
    Ok(id)
}

/// Select the agent-offered permission option for a decision, by
/// `kind` (allow_once/allow_always/reject_once/reject_always).
/// optionIds are agent-chosen: hardcoding "allow-always" (the fake
/// agent's id) made Copilot treat Always Allow as an unknown option
/// and reject by host policy with no HITL (LI 2026-12-24).
pub fn choose_permission_option(options: &Value, decision: &str) -> Option<String> {
    let opts = options.as_array()?;
    let want: &[&str] = match decision {
        "allow_once" => &["allow_once", "allow_always"],
        "always_allow" => &["allow_always", "allow_once"],
        _ => &["reject_once", "reject_always"],
    };
    for kind in want {
        if let Some(o) = opts.iter().find(|o| o["kind"] == *kind) {
            if let Some(id) = o["optionId"].as_str() {
                return Some(id.to_string());
            }
        }
    }
    // Fallback: id/name heuristics for agents omitting kind.
    let needles: &[&str] = match decision {
        "allow_once" => &["allow_once", "allow-once", "allow"],
        "always_allow" => &["allow_always", "allow-always", "always", "allow"],
        _ => &["reject", "deny", "cancel"],
    };
    for needle in needles {
        if let Some(o) = opts.iter().find(|o| {
            o["optionId"]
                .as_str()
                .map(|id| id.to_lowercase().contains(needle))
                .unwrap_or(false)
        }) {
            if let Some(id) = o["optionId"].as_str() {
                return Some(id.to_string());
            }
        }
    }
    None
}

/// First absolute target path in a permission toolCall (locations or
/// rawInput), for approval display + grant scoping.
pub fn extract_target_path(tool_call: &Value) -> Option<String> {
    if let Some(locs) = tool_call["locations"].as_array() {
        for loc in locs {
            if let Some(p) = loc["path"].as_str().filter(|p| p.starts_with('/')) {
                return Some(p.to_string());
            }
        }
    }
    fn walk(v: &Value, depth: usize) -> Option<String> {
        if depth > 4 {
            return None;
        }
        match v {
            Value::Object(map) => {
                for key in ["path", "file", "directory", "dir", "cwd", "target"] {
                    if let Some(p) = map.get(key).and_then(|x| x.as_str()) {
                        if p.starts_with('/') {
                            return Some(p.to_string());
                        }
                    }
                }
                map.values().find_map(|x| walk(x, depth + 1))
            }
            Value::Array(items) => items.iter().find_map(|x| match x {
                Value::String(t) if t.starts_with('/') => Some(t.clone()),
                _ => walk(x, depth + 1),
            }),
            _ => None,
        }
    }
    walk(&tool_call["rawInput"], 0)
}

/// Canonical, prefix-boundary-safe containment: /a/bc is NOT within
/// /a/b; symlinks resolved when the path exists.
pub fn path_within(root: &str, path: &str) -> bool {
    let canon = |p: &str| {
        let abs = std::fs::canonicalize(p)
            .unwrap_or_else(|_| crate::config::Config::absolutize(std::path::Path::new(p)));
        // Lexically resolve . / .. so /tmp/ws/../other cannot sneak in
        // when the path does not exist yet.
        let mut out = std::path::PathBuf::new();
        for c in abs.components() {
            match c {
                std::path::Component::ParentDir => {
                    out.pop();
                }
                std::path::Component::CurDir => {}
                other => out.push(other.as_os_str()),
            }
        }
        out
    };
    let root = canon(root);
    let path = canon(path);
    path == root || path.starts_with(&root)
}

/// E9: ACP protocol version RAXOR offers at `initialize`. The v1 wire
/// is the only wire the bridge speaks; `RAXOR_ACP_V2=1` is a preview
/// opt-in that is recorded in the negotiation record but does NOT
/// offer or accept v2 — speaking v1 methods after negotiating v2
/// would be a fake v2 wire. The SDK's v2 schema is compile-checked
/// behind raxor-protocol's `acp-v2-preview` cargo feature (default
/// off, not wired); see docs/DECISIONS.md.
pub const ACP_REQUESTED_VERSION: i64 = 1;

pub fn acp_v2_preview_enabled() -> bool {
    std::env::var("RAXOR_ACP_V2")
        .map(|v| v == "1")
        .unwrap_or(false)
}

/// Validate the agent's `initialize` protocolVersion against what we
/// offered. ACP negotiation: the agent answers with a version it
/// supports, never above the client's offer. Anything but the offered
/// v1 is rejected — including v2 while the preview flag is on, since
/// no v2 wire is implemented yet.
pub fn negotiate_protocol(requested: i64, returned: i64, v2_preview: bool) -> Result<i64, String> {
    if returned == requested && returned == ACP_REQUESTED_VERSION {
        return Ok(returned);
    }
    Err(format!(
        "unsupported ACP protocolVersion {returned} (offered v{requested}; \
         v2 preview flag {} does not enable a v2 wire yet — agent must \
         negotiate v1)",
        if v2_preview { "RAXOR_ACP_V2=1" } else { "off" }
    ))
}

/// E9 session setup plan for a (re)spawned agent connection.
/// `session/resume` (sessionCapabilities.resume) is preferred: it
/// reattaches without replaying history. `session/load`
/// (loadSession) replays the whole history as session/update
/// notifications, which the bridge folds into state only (no run is
/// listening during ensure_session, so nothing is re-persisted as
/// messages). No prior id or no advertisement => session/new.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionSetup {
    New,
    Resume(String),
    Load(String),
}

pub fn agent_supports_resume(caps: &Value) -> bool {
    // Schema: sessionCapabilities.resume = {} (object) when supported.
    let r = &caps["sessionCapabilities"]["resume"];
    r.is_object() || r.as_bool() == Some(true)
}
pub fn agent_supports_load(caps: &Value) -> bool {
    caps["loadSession"].as_bool() == Some(true)
}

/// Ordered setup attempts: resume, then load, then new. Callers fall
/// through on error (e.g. agent forgot the session after its own
/// restart) and record why in the negotiation record.
pub fn plan_session_setup(caps: &Value, prior_session_id: Option<&str>) -> Vec<SessionSetup> {
    let mut plan = Vec::new();
    if let Some(prior) = prior_session_id.filter(|p| !p.is_empty()) {
        if agent_supports_resume(caps) {
            plan.push(SessionSetup::Resume(prior.to_string()));
        }
        if agent_supports_load(caps) {
            plan.push(SessionSetup::Load(prior.to_string()));
        }
    }
    plan.push(SessionSetup::New);
    plan
}

pub async fn ensure_session(
    st: &AppState,
    session_record_id: &str,
) -> anyhow::Result<Arc<AcpHandle>> {
    ensure_session_with_cwd(st, session_record_id, None, None).await
}

/// Pilot: workflow agent tasks pin workspace/worktree on the run, so
/// their session record carries an explicit cwd/workspace instead of
/// inheriting whatever the conversation is currently bound to.
pub async fn ensure_session_with_cwd(
    st: &AppState,
    session_record_id: &str,
    cwd_override: Option<&str>,
    workspace_override: Option<Option<&str>>,
) -> anyhow::Result<Arc<AcpHandle>> {
    let sess = fetch_one(
        &st.pool,
        "SELECT * FROM acp_sessions WHERE id = ?",
        &[json!(session_record_id)],
    )
    .await?
    .ok_or_else(|| anyhow::anyhow!("session not found"))?;
    let agent_id = sess["agent_id"].as_str().unwrap_or("fake").to_string();
    let agent = fetch_one(
        &st.pool,
        "SELECT * FROM agents WHERE id = ?",
        &[json!(agent_id)],
    )
    .await?
    .ok_or_else(|| anyhow::anyhow!("agent not found"))?;
    let conv = fetch_one(
        &st.pool,
        "SELECT * FROM conversations WHERE id = ?",
        &[json!(sess["conversation_id"].as_str().unwrap_or(""))],
    )
    .await?;
    let cwd = match cwd_override {
        Some(c) => crate::config::Config::absolutize(std::path::Path::new(c))
            .to_string_lossy()
            .to_string(),
        None => desired_cwd(st, conv.as_ref()).await,
    };
    {
        // Reuse the live handle only if it was created in this cwd.
        let existing = st.acp.lock().await.sessions.get(session_record_id).cloned();
        if let Some(h) = existing {
            if h.cwd.lock().await.as_deref() == Some(cwd.as_str()) {
                return Ok(h);
            }
            st.acp.lock().await.sessions.remove(session_record_id);
        }
    }
    let transport = agent["transport"].as_str().unwrap_or("stdio").to_string();
    // C2: host frontend tools are exposed to the agent as a real
    // MCP server (this binary, `frontend-mcp`) in session setup —
    // real agents refuse prompt-text tool catalogs (LI 2026-12-25,
    // Copilot). Stdio agents spawn it locally; remote agents cannot
    // run a local command, so they get no frontend MCP server.
    let mcp_servers = if transport == "stdio" {
        let token = st.frontend_mcp.token_for(session_record_id).await;
        crate::frontend_mcp::mcp_servers_json(&st.cfg.bind, session_record_id, &token)
    } else {
        json!([])
    };
    let handle = match transport.as_str() {
        "stdio" => {
            let command = agent["command"]
                .as_str()
                .unwrap_or("raxor-fake-agent")
                .to_string();
            let command = if agent["id"] == "fake" {
                st.cfg.fake_agent_bin.clone()
            } else {
                command
            };
            let args: Vec<String> = agent["args_json"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            spawn_stdio(&command, &args, &cwd).await?
        }
        "remote-ws" | "remote-http" => {
            // Per-agent HTTP ACP endpoint (e.g. another RAXOR's
            // ACP proxy: https://host/acp/v1/copilot) wins over
            // the global RAXOR_REMOTE_ACP_URL fallback.
            let url = agent["endpoint_ref"]
                .as_str()
                .filter(|u| !u.is_empty())
                .map(|u| u.to_string())
                .or_else(|| st.cfg.remote_acp_url.clone())
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "remote ACP agent has no endpoint_ref and RAXOR_REMOTE_ACP_URL not configured"
                    )
                })?;
            // Key: env_refs_json {"api_key":"env:NAME"} resolved
            // from server env; never stored. Falls back to
            // ACP_TUNNEL_TOKEN.
            let env_refs: Value = agent["env_refs_json"]
                .as_str()
                .and_then(|t| serde_json::from_str(t).ok())
                .unwrap_or_else(|| agent["env_refs_json"].clone());
            let key = env_refs["api_key"]
                .as_str()
                .and_then(|r| r.strip_prefix("env:"))
                .and_then(|name| std::env::var(name).ok())
                .or_else(|| st.cfg.acp_tunnel_token.clone());
            crate::remote::connect(&url, key.as_deref()).await?
        }
        other => anyhow::bail!("unknown ACP transport {other}"),
    };
    // Seed folded state from the durable row (reload/restart) and bind
    // persistence before initialize so early updates are captured.
    handle
        .bind_persistence(
            st.pool.clone(),
            session_record_id.to_string(),
            sess["conversation_id"].as_str().unwrap_or("").to_string(),
            sess["state_json"].clone(),
        )
        .await;
    let v2_preview = acp_v2_preview_enabled();
    let init = handle
        .request(
            "initialize",
            json!({
                "protocolVersion": ACP_REQUESTED_VERSION,
                "clientCapabilities": {
                    "fs": {"readTextFile": false, "writeTextFile": false},
                    "terminal": false,
                    "session": {"notices": {}, "compaction": {}, "configOptions": {}},
                    "subagents": {},
                    "plan": {},
                    "elicitation": {"form": {}}
                },
                "clientInfo": {"name": "raxor-server", "version": env!("CARGO_PKG_VERSION")}
            }),
        )
        .await?;
    let returned = init["protocolVersion"].as_i64().unwrap_or(0);
    let version = negotiate_protocol(ACP_REQUESTED_VERSION, returned, v2_preview)
        .map_err(|e| anyhow::anyhow!(e))?;
    let caps = init["agentCapabilities"].clone();
    *handle.capabilities.lock().await = caps.clone();
    // E9 restart-continue: a durable acp_session_id from a previous
    // server/agent process is reattached capability-gated
    // (resume > load > new), never blindly. Only when the recorded
    // cwd still matches: a workspace rebind supersedes the record in
    // resolve_session_record, and resuming into the wrong cwd would
    // resurrect the old workspace session.
    // Remote ACP: cwd must exist on the AGENT host, not this
    // server. env_refs_json {"cwd":"/path/on/agent/host"}
    // overrides; default "/" (exists everywhere) instead of
    // this server's workspace path, which the remote agent
    // rejects ("Directory does not exist") or hangs on.
    let agent_cwd = if transport.starts_with("remote") {
        let env_refs: Value = agent["env_refs_json"]
            .as_str()
            .and_then(|t| serde_json::from_str(t).ok())
            .unwrap_or_else(|| agent["env_refs_json"].clone());
        env_refs["cwd"]
            .as_str()
            .filter(|c| !c.is_empty())
            .unwrap_or("/")
            .to_string()
    } else {
        cwd.clone()
    };
    let prior_session_id = sess["acp_session_id"]
        .as_str()
        .filter(|p| !p.is_empty())
        .filter(|_| sess["cwd"].as_str().map(|c| c == cwd).unwrap_or(true))
        .map(|p| p.to_string());
    let plan = plan_session_setup(&caps, prior_session_id.as_deref());
    let mut negotiation = json!({
        "requestedProtocolVersion": ACP_REQUESTED_VERSION,
        "negotiatedProtocolVersion": version,
        "v2PreviewEnabled": v2_preview,
        "agentInfo": init["agentInfo"].clone(),
        "loadSession": agent_supports_load(&caps),
        "resume": agent_supports_resume(&caps),
        "priorSessionId": prior_session_id,
        "sessionSetup": "new",
        "fallbacks": [],
        // C1 branch fork record: which branch this session serves and
        // how it was established. Resume/load reattach the SOURCE
        // session (ACP has no fork-point parameter), so agent context
        // may include the original branch beyond the fork point.
        "branchId": sess["branch_id"].clone(),
        "forkedFromMessageId": sess["forked_from_message_id"].clone(),
    });
    let mut setup_result: Option<(String, Value)> = None;
    for step in &plan {
        match step {
            SessionSetup::Resume(prior) | SessionSetup::Load(prior) => {
                let method = if matches!(step, SessionSetup::Resume(_)) {
                    "session/resume"
                } else {
                    "session/load"
                };
                match handle
                    .request(
                        method,
                        json!({"sessionId": prior, "cwd": agent_cwd, "mcpServers": mcp_servers}),
                    )
                    .await
                {
                    Ok(resp) => {
                        negotiation["sessionSetup"] =
                            json!(method.strip_prefix("session/").unwrap());
                        setup_result = Some((prior.clone(), resp));
                        break;
                    }
                    Err(e) => {
                        // Agent advertised but cannot reattach (forgot
                        // the session, cwd mismatch, ...): fall through
                        // to the next plan step, recording why. The
                        // conversation/history in RAXOR survive; only
                        // the agent-side context restarts on session/new.
                        negotiation["fallbacks"]
                            .as_array_mut()
                            .unwrap()
                            .push(json!({"method": method, "error": e.to_string()}));
                    }
                }
            }
            SessionSetup::New => {}
        }
    }
    let (acp_id, setup_resp) = match setup_result {
        Some(pair) => pair,
        None => {
            let new_sess = handle
                .request(
                    "session/new",
                    json!({"cwd": agent_cwd, "mcpServers": mcp_servers}),
                )
                .await?;
            let id = new_sess["sessionId"].as_str().unwrap_or("").to_string();
            (id, new_sess)
        }
    };
    *handle.acp_session_id.lock().await = Some(acp_id.clone());
    *handle.cwd.lock().await = Some(cwd.clone());
    *handle.negotiation.lock().await = negotiation.clone();
    {
        // session/new|load|resume carry modes + configOptions; seed
        // folded state so the composer selectors work pre-prompt, and
        // mirror the negotiation record for durable inspection.
        let mut state = handle.session_state.lock().await;
        seed_setup_state(&mut state, &setup_resp);
        state["acp"]["negotiation"] = negotiation.clone();
    }
    handle.persist_state().await;
    // C1: a pending fork seed resolves to resumed/loaded when the
    // source session reattached; session/new leaves it 'pending' so
    // the first prompt carries the labelled branch-history seed.
    let setup_name = negotiation["sessionSetup"].as_str().unwrap_or("new");
    if sess["seed_mode"].as_str() == Some("pending") && matches!(setup_name, "resume" | "load") {
        let _ = execute(
            &st.pool,
            "UPDATE acp_sessions SET seed_mode=? WHERE id=?",
            &[
                json!(if setup_name == "resume" {
                    "resumed"
                } else {
                    "loaded"
                }),
                json!(session_record_id),
            ],
        )
        .await;
    }
    let session_workspace = match workspace_override {
        Some(w) => w.map(|w| json!(w)).unwrap_or(Value::Null),
        None => conv
            .as_ref()
            .and_then(|c| c["primary_workspace_id"].as_str())
            .map(|w| json!(w))
            .unwrap_or(Value::Null),
    };
    execute(&st.pool,
        "UPDATE acp_sessions SET acp_session_id=?, status='active', protocol_revision=?, cwd=?, workspace_id=?, updated_at=? WHERE id=?",
        &[json!(acp_id), json!(version.to_string()), json!(cwd),
          session_workspace,
          json!(now_rfc3339()), json!(session_record_id)]).await?;
    st.acp
        .lock()
        .await
        .sessions
        .insert(session_record_id.to_string(), handle.clone());
    Ok(handle)
}

pub struct RunEmitter {
    pub st: AppState,
    pub run_id: String,
    pub workflow_id: Option<String>,
    pub tx: mpsc::Sender<Event>,
    pub sequence: Arc<AtomicI64>,
}

impl RunEmitter {
    pub async fn emit(&self, event: Value) {
        let seq = self.sequence.fetch_add(1, Ordering::SeqCst) + 1;
        let kind = event["type"].as_str().unwrap_or("CUSTOM").to_string();
        let _ = execute(&self.st.pool,
            "INSERT INTO workflow_events (event_id,run_id,workflow_id,sequence,kind,payload_json,source,created_at) VALUES (?,?,?,?,?,?,?,?)",
            &[json!(new_id()), json!(self.run_id),
              self.workflow_id.clone().map(|w| json!(w)).unwrap_or(Value::Null),
              json!(seq), json!(kind), json!(event.to_string()), json!("acp"), json!(now_rfc3339())]).await;
        let _ = execute(
            &self.st.pool,
            "UPDATE runs SET event_sequence=? WHERE id=?",
            &[json!(seq), json!(self.run_id)],
        )
        .await;
        let sse = Event::default()
            .id(make_cursor(seq))
            .event(kind)
            .data(event.to_string());
        let _ = self.tx.send(sse).await;
    }
}

fn sse_response(rx: mpsc::Receiver<Event>) -> Response {
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv()
            .await
            .map(|e| (Ok::<Event, std::io::Error>(e), rx))
    });
    Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response()
}

async fn create_projection(st: &AppState, run_id: &str) -> anyhow::Result<String> {
    let wf_id = new_id();
    let rev_id = new_id();
    let now = now_rfc3339();
    execute(&st.pool, "INSERT INTO workflows (id,run_id,status,current_revision,created_at,updated_at) VALUES (?,?, 'active',1,?,?)",
        &[json!(wf_id), json!(run_id), json!(now), json!(now)]).await?;
    execute(&st.pool, "INSERT INTO workflow_revisions (id,workflow_id,revision,run_id,status,graph_json,created_at,created_by) VALUES (?,?,1,?,'active',?,?,?)",
        &[json!(rev_id), json!(wf_id), json!(run_id),
          json!(serde_json::to_string(&raxor_workflow::run_projection_net(&wf_id)).unwrap_or_default()),
          json!(now), json!("raxor-server")]).await?;
    for place in [
        "input",
        "running",
        "waiting_approval",
        "done",
        "failed",
        "cancelled",
    ] {
        execute(&st.pool, "INSERT INTO workflow_places (id,workflow_revision_id,place_key,kind,label) VALUES (?,?,?,?,?)",
            &[json!(new_id()), json!(rev_id), json!(place), json!("state"), json!(place)]).await?;
    }
    for (key, class) in [
        ("prompt", "semantic"),
        ("approval", "deterministic"),
        ("complete", "semantic"),
    ] {
        execute(&st.pool, "INSERT INTO workflow_transitions (id,workflow_revision_id,transition_key,node_class) VALUES (?,?,?,?)",
            &[json!(new_id()), json!(rev_id), json!(key), json!(class)]).await?;
    }
    let input_place = fetch_one(
        &st.pool,
        "SELECT id FROM workflow_places WHERE workflow_revision_id=? AND place_key='input'",
        &[json!(rev_id)],
    )
    .await?;
    execute(&st.pool,
        "INSERT INTO workflow_tokens (id,workflow_revision_id,run_id,token_key,place_id,state,provenance_json,created_at,updated_at) VALUES (?,?,?,?,?,'active',?,?,?)",
        &[json!(new_id()), json!(rev_id), json!(run_id), json!("main"),
          input_place.map(|r| r["id"].clone()).unwrap_or(Value::Null),
          json!("{}"), json!(now), json!(now)]).await?;
    Ok(wf_id)
}

async fn move_token(st: &AppState, run_id: &str, place_key: &str, state: &str) {
    let _ = execute(
        &st.pool,
        "UPDATE workflow_tokens SET place_id=(SELECT p.id FROM workflow_places p \
         JOIN workflow_tokens t ON t.workflow_revision_id=p.workflow_revision_id \
         WHERE t.run_id=? AND p.place_key=? LIMIT 1), state=?, updated_at=? WHERE run_id=?",
        &[
            json!(run_id),
            json!(place_key),
            json!(state),
            json!(now_rfc3339()),
            json!(run_id),
        ],
    )
    .await;
}

/// Stamp the Petri run projection on a non-ACP run row (LLM,
/// workflow-profile, `/r`, slash-error): create the projection,
/// set `runs.workflow_id`, and move the main token to `place_key`.
/// Without this the Petri Workflow dialog (which filters runs to
/// `workflow_id`) never populates for those conversations, and the
/// run's `workflow_events` rows carry no workflow. Idempotent per
/// run: a run that already has a projection (duplicate runId
/// submission — those inserts are ON CONFLICT DO NOTHING) keeps
/// it, token untouched, so events never split across projections.
/// Returns the workflow id for the run's `RunEmitter`.
async fn stamp_run_projection(
    st: &AppState,
    run_id: &str,
    place_key: &str,
    state: &str,
) -> anyhow::Result<String> {
    if let Some(existing) = fetch_one(
        &st.pool,
        "SELECT workflow_id FROM runs WHERE id=?",
        &[json!(run_id)],
    )
    .await?
    .and_then(|r| r["workflow_id"].as_str().map(str::to_string))
    .filter(|w| !w.is_empty())
    {
        return Ok(existing);
    }
    let workflow_id = create_projection(st, run_id).await?;
    execute(
        &st.pool,
        "UPDATE runs SET workflow_id=? WHERE id=? AND workflow_id IS NULL",
        &[json!(workflow_id), json!(run_id)],
    )
    .await?;
    move_token(st, run_id, place_key, state).await;
    Ok(workflow_id)
}

pub(crate) fn capability_for_tool(params: &Value) -> String {
    match params["toolCall"]["kind"].as_str().unwrap_or("") {
        "execute" => "shell.exec".into(),
        "edit" | "delete" | "move" => "fs.write".into(),
        "read" | "search" => "fs.read".into(),
        "fetch" => "net.access".into(),
        other if !other.is_empty() => format!("tool.{other}"),
        _ => "tool.unknown".into(),
    }
}

/// Human label for what an Always-Allow grant covers, stored in
/// the approval's target_json as `grantScope` (with `grantRoot`)
/// so the approval card can label the button honestly.
pub(crate) fn grant_scope_label(capability: &str) -> String {
    format!("{capability} in this workspace/conversation")
}

// ---------- scoped Always-Allow grants (LI 2026-12-27) ----------
//
// The user picks how wide an Always-Allow grant is:
//   exact      — this one file / this exact shell command
//   directory  — files under one directory (`<dir>/*`, subtree);
//                for shell, commands matching a prefix pattern
//                (e.g. `npm run *`) — the pattern analogue of a
//                directory
//   workspace  — everything under the workspace root (`<root>/*`);
//                for shell, any command run in that workspace
//   capability — the capability anywhere, still bounded by the
//                grant's session/workspace/conversation scope
//
// Defaults when the decision body carries no `grant_scope`
// (LI 2026-12-27, scoped lifting for all tools, no yolo):
// read -> `workspace`, write -> `directory` (the file's
// directory /*), shell -> command-prefix (`directory` scope
// with a pattern like `npm run *`; exact when no safe prefix
// can be suggested, e.g. a chained command). Path-less
// capabilities (MCP, network, handlers) default to
// `workspace` when a root is bound (for MCP the capability
// already names the one tool), else `capability`. Exact and
// capability remain one click away in
// `scopeOptions` for every tool that can express them.
//
// Grant lifetime (`grant_expiry`: session|workspace|none)
// defaults to `session` for exact/directory/prefix grants and
// `workspace` for workspace/capability grants: narrow grants
// die with the conversation/session, wide ones are bound to
// the workspace. `none` keeps every binding (no expiry).
// Grants stay visible/revocable via /api/v1/capability-grants
// (PATCH revoked_at); expires_at is still honoured at lookup.
//
// Storage reuses the existing capability_grants columns (no
// migration): `target_pattern` carries
// `scope:<scope>@<expiry>` plus, for shell,
// `:<command-or-pattern>`; `target_path` carries the
// exact file / directory / workspace root, or NULL for
// capability-wide. Rows without the `scope:` prefix are legacy
// grants and keep their previous matching semantics (see
// find_grant_scoped).

pub(crate) const GRANT_SCOPES: [&str; 4] = ["exact", "directory", "workspace", "capability"];
pub(crate) const GRANT_EXPIRIES: [&str; 3] = ["session", "workspace", "none"];

/// Default grant lifetime for a scope (see above).
pub(crate) fn default_grant_expiry(scope: &str) -> &'static str {
    match scope {
        "workspace" | "capability" => "workspace",
        _ => "session",
    }
}

pub(crate) fn is_shell_capability(capability: &str) -> bool {
    capability == "shell.exec" || capability.ends_with(".shell") || capability == "shell"
}

/// Shell command in an ACP toolCall (rawInput.command/cmd), for
/// grant scoping. Title is display text, never a command.
pub fn extract_command(tool_call: &Value) -> Option<String> {
    for key in ["command", "cmd", "script"] {
        if let Some(c) = tool_call["rawInput"][key]
            .as_str()
            .map(str::trim)
            .filter(|c| !c.is_empty())
        {
            return Some(c.to_string());
        }
    }
    None
}

pub(crate) fn default_grant_scope(
    capability: &str,
    target_path: Option<&str>,
    command: Option<&str>,
    grant_root: Option<&str>,
) -> &'static str {
    if is_shell_capability(capability) {
        return match command.map(str::trim).filter(|c| !c.is_empty()) {
            // Command-prefix by default; exact when the command
            // has no safe prefix (separators/chaining).
            Some(cmd) if suggested_shell_pattern(cmd) != normalize_command(cmd) => "directory",
            Some(_) => "exact",
            None if grant_root.is_some() => "workspace",
            None => "capability",
        };
    }
    let write_like = ["write", "edit", "delete", "move", "mutat"]
        .iter()
        .any(|k| capability.contains(k));
    if write_like {
        // Write -> the file's directory /*.
        if target_path.is_some_and(|p| parent_dir(p).is_some()) {
            return "directory";
        }
        return if grant_root.is_some() {
            "workspace"
        } else {
            "capability"
        };
    }
    if capability.contains("read") || capability.contains("search") {
        // Read -> workspace.
        return if grant_root.is_some() || target_path.is_some() {
            "workspace"
        } else {
            "capability"
        };
    }
    if target_path.is_some() || grant_root.is_some() {
        "workspace"
    } else {
        "capability"
    }
}

fn normalize_command(command: &str) -> String {
    command.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Sensible prefix pattern for a shell command: `npm run build`
/// -> `npm run *`, `cargo test --release` -> `cargo test *`,
/// `ls -la` -> `ls *`. A command containing shell separators
/// (`;`, `&&`, pipes, substitution, redirection) gets no prefix
/// suggestion — only its exact form is offered, so a prefix
/// grant can never silently cover a chained command.
pub(crate) fn suggested_shell_pattern(command: &str) -> String {
    let cmd = normalize_command(command);
    if cmd.is_empty() || cmd.contains([';', '&', '|', '`', '\n', '<', '>']) || cmd.contains("$(") {
        return cmd;
    }
    let mut tokens = cmd.split_whitespace();
    let Some(first) = tokens.next() else {
        return cmd;
    };
    // Leading VAR=value assignments are not the program.
    let mut program = first;
    let mut rest: Vec<&str> = tokens.collect();
    while program.contains('=') && !program.starts_with('=') {
        match rest.first() {
            Some(next) => {
                program = next;
                rest.remove(0);
            }
            None => break,
        }
    }
    let plain_word = |t: &str| {
        !t.is_empty()
            && t.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'))
            && !t.starts_with('-')
    };
    // Two-token prefix when the second token looks like a
    // subcommand (npm run, cargo test, git status, …).
    if let Some(second) = rest.first().filter(|t| plain_word(t)) {
        format!("{program} {second} *")
    } else {
        format!("{program} *")
    }
}

/// Does a stored shell pattern cover `command`?
/// - `*` covers any command.
/// - `<prefix> *` covers the prefix alone or with arguments,
///   but never a command whose argument tail chains another
///   command (`;`, `&&`, `|`, substitution, redirection, …):
///   `npm run *` must not auto-allow `npm run x; rm -rf ~`.
/// - anything else is an exact command (whitespace-normalized).
pub(crate) fn shell_pattern_matches(pattern: &str, command: &str) -> bool {
    let pattern = normalize_command(pattern);
    let command = normalize_command(command);
    if pattern == "*" {
        return !command.is_empty();
    }
    if let Some(prefix) = pattern.strip_suffix(" *") {
        if command == prefix {
            return true;
        }
        let Some(tail) = command
            .strip_prefix(prefix)
            .and_then(|t| t.strip_prefix(' '))
        else {
            return false;
        };
        return !tail.contains([';', '&', '|', '`', '\n', '<', '>']) && !tail.contains("$(");
    }
    pattern == command
}

fn parent_dir(path: &str) -> Option<String> {
    std::path::Path::new(path)
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .filter(|p| !p.is_empty())
}

/// The Always-Allow scope choices for one approval, stored in
/// target_json as `scopeOptions` for the UI: each entry is
/// `{scope, label, pattern, targetPath, default}` and the UI
/// sends the chosen `scope` back as `grant_scope` (optionally
/// with an edited `grant_pattern`) on the decision.
pub(crate) fn grant_scope_options(
    capability: &str,
    target_path: Option<&str>,
    grant_root: Option<&str>,
    command: Option<&str>,
) -> Value {
    let default = default_grant_scope(capability, target_path, command, grant_root);
    let mut options: Vec<Value> = Vec::new();
    let mut push = |scope: &str, label: String, pattern: Option<String>, target: Option<&str>| {
        options.push(json!({
            "scope": scope,
            "label": label,
            "pattern": pattern,
            "targetPath": target,
            "default": scope == default,
            // Default lifetime for this scope; the decision may
            // override with grant_expiry session|workspace|none.
            "expiry": default_grant_expiry(scope),
        }));
    };
    if is_shell_capability(capability) {
        if let Some(cmd) = command.map(str::trim).filter(|c| !c.is_empty()) {
            push(
                "exact",
                format!("This exact command: {cmd}"),
                Some(cmd.to_string()),
                grant_root,
            );
            let suggested = suggested_shell_pattern(cmd);
            if suggested != cmd {
                push(
                    "directory",
                    format!("Commands matching `{suggested}`"),
                    Some(suggested),
                    grant_root,
                );
            }
        }
        if let Some(root) = grant_root {
            push(
                "workspace",
                format!("Any shell command in this workspace ({root}/*)"),
                Some("*".into()),
                Some(root),
            );
        }
        push(
            "capability",
            "Any shell command in this conversation/session".into(),
            Some("*".into()),
            None,
        );
    } else {
        if let Some(path) = target_path.filter(|p| !p.is_empty()) {
            if Some(path) != grant_root {
                push(
                    "exact",
                    format!("This file only: {path}"),
                    Some(path.to_string()),
                    Some(path),
                );
                if let Some(dir) = parent_dir(path) {
                    push(
                        "directory",
                        format!("Directory {dir}/*"),
                        Some(format!("{dir}/*")),
                        Some(&dir),
                    );
                }
            }
        }
        if let Some(root) = grant_root {
            push(
                "workspace",
                format!("Workspace {root}/*"),
                Some(format!("{root}/*")),
                Some(root),
            );
        }
        push(
            "capability",
            format!("All {capability} in this conversation/session"),
            Some("*".into()),
            None,
        );
    }
    // The default must be one of the offered options (e.g. a
    // shell approval with no extractable command).
    if !options.iter().any(|o| o["default"] == json!(true)) {
        if let Some(last) = options.last_mut() {
            last["default"] = json!(true);
        }
    }
    Value::Array(options)
}

/// A resolved Always-Allow grant ready to store.
pub(crate) struct ResolvedGrant {
    pub scope: &'static str,
    /// capability_grants.target_pattern
    pub target_pattern: String,
    /// capability_grants.target_path
    pub target_path: Option<String>,
    /// Human label recorded on the approval (grantScope).
    pub label: String,
    /// The pattern the user effectively chose (grantPattern).
    pub pattern: Option<String>,
    /// session | workspace | none (grant_expiry).
    pub expiry: &'static str,
}

/// Resolve a decision body's `grant_scope`/`grant_pattern`
/// against the approval being decided. Errors are user-facing
/// (400): an unknown scope or an unusable pattern must not
/// silently widen or narrow the grant.
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_grant_scope(
    capability: &str,
    target_path: Option<&str>,
    grant_root: Option<&str>,
    command: Option<&str>,
    requested_scope: Option<&str>,
    grant_pattern: Option<&str>,
    requested_expiry: Option<&str>,
    // Whether the approval carries a workspace / a
    // session-or-conversation binding the expiry can attach to.
    has_workspace: bool,
    has_session: bool,
) -> Result<ResolvedGrant, String> {
    let scope: &'static str = match requested_scope.map(str::trim).filter(|s| !s.is_empty()) {
        None => default_grant_scope(capability, target_path, command, grant_root),
        Some(s) => GRANT_SCOPES
            .iter()
            .copied()
            .find(|known| *known == s)
            .ok_or_else(|| {
                format!("grant_scope must be exact|directory|workspace|capability, got {s:?}")
            })?,
    };
    let pattern = grant_pattern
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_string);
    if pattern.as_ref().is_some_and(|p| p.len() > 1024) {
        return Err("grant_pattern too long (max 1024 chars)".into());
    }
    let expiry: &'static str = match requested_expiry.map(str::trim).filter(|e| !e.is_empty()) {
        None => default_grant_expiry(scope),
        Some(e) => GRANT_EXPIRIES
            .iter()
            .copied()
            .find(|known| *known == e)
            .ok_or_else(|| format!("grant_expiry must be session|workspace|none, got {e:?}"))?,
    };
    // Attach the lifetime to a binding that exists: a workspace
    // lifetime with no workspace degrades to session and vice
    // versa (recorded expiry is the effective one).
    let expiry = match expiry {
        "workspace" if !has_workspace && has_session => "session",
        "session" if !has_session && has_workspace => "workspace",
        e => e,
    };
    let shell = is_shell_capability(capability);
    let root = grant_root.filter(|r| !r.is_empty());
    let target = target_path.filter(|p| !p.is_empty());
    let cmd = command.map(str::trim).filter(|c| !c.is_empty());

    // Resolve a user-supplied filesystem pattern to a path:
    // `<dir>/*` -> `<dir>`, relative -> under the grant root.
    let fs_pattern_path = |p: &str| -> Result<String, String> {
        let base = p.strip_suffix("/*").unwrap_or(p);
        if base.contains('*') {
            return Err(format!(
                "grant_pattern {p:?} is not supported for {capability}: \
                 use an exact path or a directory pattern like /path/to/dir/*"
            ));
        }
        let path = std::path::Path::new(base);
        if path.is_absolute() {
            Ok(base.to_string())
        } else if let Some(root) = root {
            Ok(std::path::Path::new(root)
                .join(path)
                .to_string_lossy()
                .to_string())
        } else {
            Err(format!(
                "grant_pattern {p:?} is relative and no workspace root is known"
            ))
        }
    };

    let (stored_pattern, stored_path, label, effective_pattern) = match scope {
        "capability" => {
            let pat = if shell {
                Some(pattern.clone().unwrap_or_else(|| "*".into()))
            } else {
                pattern.clone()
            };
            // A capability grant with a narrowing pattern is
            // really a pattern grant; keep the pattern so
            // matching honours it (shell) instead of widening.
            let stored = match (&pat, shell) {
                (Some(p), true) => format!("scope:capability@{expiry}:{p}"),
                _ => format!("scope:capability@{expiry}"),
            };
            (
                stored,
                None,
                format!("All {capability} in this conversation/session"),
                pat,
            )
        }
        "workspace" => {
            let root = root.ok_or_else(|| {
                "grant_scope workspace needs a workspace root, but none is bound \
                 to this approval; use capability instead"
                    .to_string()
            })?;
            if shell {
                let pat = pattern.clone().unwrap_or_else(|| "*".into());
                (
                    format!("scope:workspace@{expiry}:{pat}"),
                    Some(root.to_string()),
                    format!("Any shell command in this workspace ({root}/*)"),
                    Some(pat),
                )
            } else {
                (
                    format!("scope:workspace@{expiry}"),
                    Some(root.to_string()),
                    format!("{capability} in workspace {root}/*"),
                    Some(format!("{root}/*")),
                )
            }
        }
        "directory" => {
            if shell {
                let pat = match pattern.clone() {
                    Some(p) => p,
                    None => cmd
                        .map(suggested_shell_pattern)
                        .filter(|p| Some(p.as_str()) != cmd)
                        .ok_or_else(|| {
                            "grant_scope directory for shell needs a grant_pattern \
                             like \"npm run *\" (no prefix could be suggested \
                             for this command)"
                                .to_string()
                        })?,
                };
                (
                    format!("scope:directory@{expiry}:{pat}"),
                    root.map(str::to_string),
                    format!("Shell commands matching `{pat}`"),
                    Some(pat),
                )
            } else {
                let dir = match pattern.as_deref() {
                    Some(p) => fs_pattern_path(p)?,
                    None => target.and_then(parent_dir).ok_or_else(|| {
                        "grant_scope directory needs a target file or a \
                             grant_pattern like /path/to/dir/*"
                            .to_string()
                    })?,
                };
                (
                    format!("scope:directory@{expiry}"),
                    Some(dir.clone()),
                    format!("{capability} in directory {dir}/*"),
                    Some(format!("{dir}/*")),
                )
            }
        }
        // exact
        _ => {
            if shell {
                let pat = pattern
                    .clone()
                    .or_else(|| cmd.map(str::to_string))
                    .ok_or_else(|| {
                        "grant_scope exact for shell needs the command or a \
                         grant_pattern"
                            .to_string()
                    })?;
                (
                    format!("scope:exact@{expiry}:{pat}"),
                    root.map(str::to_string),
                    format!("Shell command exactly: {pat}"),
                    Some(pat),
                )
            } else {
                let path = match pattern.as_deref() {
                    Some(p) => fs_pattern_path(p)?,
                    None => target.map(str::to_string).ok_or_else(|| {
                        "grant_scope exact needs a target file or a \
                             grant_pattern path"
                            .to_string()
                    })?,
                };
                (
                    format!("scope:exact@{expiry}"),
                    Some(path.clone()),
                    format!("{capability} for this file only: {path}"),
                    Some(path),
                )
            }
        }
    };
    Ok(ResolvedGrant {
        scope,
        target_pattern: stored_pattern,
        target_path: stored_path,
        label,
        pattern: effective_pattern,
        expiry,
    })
}

/// Parse a stored `scope:<scope>[@<expiry>][:<pattern>]`
/// target_pattern. None = legacy grant (pre-scoped row).
/// Expiry defaults to `none` for rows written before lifetimes.
fn parse_scoped_pattern(target_pattern: Option<&str>) -> Option<(&str, &str, Option<&str>)> {
    let rest = target_pattern?.strip_prefix("scope:")?;
    let (head, pattern) = match rest.split_once(':') {
        Some((head, pattern)) => (head, Some(pattern)),
        None => (rest, None),
    };
    let (scope, expiry) = match head.split_once('@') {
        Some((scope, expiry)) => (scope, expiry),
        None => (head, "none"),
    };
    (GRANT_SCOPES.contains(&scope) && GRANT_EXPIRIES.contains(&expiry))
        .then_some((scope, expiry, pattern))
}

fn paths_equal(a: &str, b: &str) -> bool {
    path_within(a, b) && path_within(b, a)
}

/// Grant lookup scoped by session OR workspace OR conversation (a
/// workspace rebind supersedes the session; an Always-Allow grant
/// for that workspace/conversation must survive it).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn find_grant(
    st: &AppState,
    session_record_id: &str,
    conversation_id: Option<&str>,
    workspace_id: Option<&str>,
    capability: &str,
    target_path: Option<&str>,
    command: Option<&str>,
) -> Option<Value> {
    find_grant_scoped(
        st,
        session_record_id,
        conversation_id,
        workspace_id,
        capability,
        target_path,
        command,
    )
    .await
}

/// Grant lookup additionally scoped by conversation (Wave A LLM
/// tool loop has no ACP session; an Always-Allow grant recorded
/// against the conversation must match later runs in it).
///
/// Matching, after the SQL session/workspace/conversation bound:
/// - Scoped grants (`target_pattern = scope:…`, see above):
///   exact = same file (canonical equality) or exact shell
///   command; directory = target within the directory subtree,
///   or shell command matching the stored prefix pattern;
///   workspace = target within the workspace root (a path-less
///   call matches: its cwd/effect is the workspace), or any
///   shell command there; capability = any target/command.
///   Shell grants that carry a root also require the call's
///   target (cwd) to be inside it when one is known.
/// - Legacy grants (no `scope:` prefix; LI 2026-12-27 widening):
///   target_path NULL = capability-wide within scope;
///   target_path a directory = containment (path-less matches);
///   target_path a file = pre-fix exact-file grant, widened to
///   the capability inside its workspace root when it carries
///   workspace/conversation scope, exact-file only when it is
///   session-only.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn find_grant_scoped(
    st: &AppState,
    session_record_id: &str,
    conversation_id: Option<&str>,
    workspace_id: Option<&str>,
    capability: &str,
    target_path: Option<&str>,
    command: Option<&str>,
) -> Option<Value> {
    let rows = fetch_all(
        &st.pool,
        "SELECT * FROM capability_grants WHERE capability=? AND revoked_at IS NULL \
         AND (expires_at IS NULL OR expires_at > ?) \
         AND (session_id=? OR (workspace_id IS NOT NULL AND workspace_id=?) \
              OR (conversation_id IS NOT NULL AND conversation_id=?)) \
         ORDER BY created_at DESC",
        &[
            json!(capability),
            json!(now_rfc3339()),
            json!(session_record_id),
            workspace_id.map(|w| json!(w)).unwrap_or(Value::Null),
            conversation_id.map(|c| json!(c)).unwrap_or(Value::Null),
        ],
    )
    .await
    .ok()?;
    for grant in rows {
        if let Some((scope, expiry, pattern)) =
            parse_scoped_pattern(grant["target_pattern"].as_str())
        {
            // Lifetime binding: a session grant must match via
            // its session/conversation (not merely the shared
            // workspace), a workspace grant via its workspace.
            // Falls back to the SQL bound when the grant carries
            // no such binding (nothing stricter to enforce).
            let same = |grant_id: &Value, call_id: Option<&str>| {
                grant_id
                    .as_str()
                    .filter(|g| !g.is_empty())
                    .is_some_and(|g| Some(g) == call_id)
            };
            let expiry_ok = match expiry {
                "session" => {
                    let bound = grant["session_id"].as_str().is_some_and(|v| !v.is_empty())
                        || grant["conversation_id"]
                            .as_str()
                            .is_some_and(|v| !v.is_empty());
                    !bound
                        || same(&grant["session_id"], Some(session_record_id))
                        || same(&grant["conversation_id"], conversation_id)
                }
                "workspace" => {
                    let bound = grant["workspace_id"]
                        .as_str()
                        .is_some_and(|v| !v.is_empty());
                    !bound || same(&grant["workspace_id"], workspace_id)
                }
                _ => true,
            };
            if !expiry_ok {
                continue;
            }
            let grant_target = grant["target_path"].as_str().filter(|t| !t.is_empty());
            // Root containment for shell pattern grants: the
            // pattern was approved in one workspace.
            let root_ok = match (grant_target, target_path) {
                (Some(root), Some(target)) => path_within(root, target),
                _ => true,
            };
            let matched = match scope {
                "capability" => match pattern {
                    // Narrowing pattern stored with the grant.
                    Some(p) if p != "*" => command.is_some_and(|c| shell_pattern_matches(p, c)),
                    _ => true,
                },
                "workspace" => {
                    let path_ok = match (grant_target, target_path) {
                        (Some(root), Some(target)) => path_within(root, target),
                        (Some(_), None) => true,
                        (None, _) => false,
                    };
                    let pattern_ok = match pattern {
                        Some(p) if p != "*" => command.is_some_and(|c| shell_pattern_matches(p, c)),
                        _ => true,
                    };
                    path_ok && pattern_ok
                }
                "directory" => {
                    if let Some(p) = pattern {
                        // Shell prefix-pattern grant.
                        root_ok && command.is_some_and(|c| shell_pattern_matches(p, c))
                    } else {
                        match (grant_target, target_path) {
                            (Some(dir), Some(target)) => path_within(dir, target),
                            _ => false,
                        }
                    }
                }
                // exact
                _ => {
                    if let Some(p) = pattern {
                        root_ok && command.is_some_and(|c| shell_pattern_matches(p, c))
                    } else {
                        match (grant_target, target_path) {
                            (Some(file), Some(target)) => paths_equal(file, target),
                            _ => false,
                        }
                    }
                }
            };
            if matched {
                return Some(grant);
            }
            continue;
        }
        // Legacy grant (see matching notes above).
        let Some(grant_target) = grant["target_path"].as_str().filter(|t| !t.is_empty()) else {
            return Some(grant); // capability-wide within its scope
        };
        if std::path::Path::new(grant_target).is_dir() {
            // Root- (or directory-) scoped grant.
            match target_path {
                None => return Some(grant),
                Some(target) if path_within(grant_target, target) => return Some(grant),
                Some(_) => continue,
            }
        }
        // Legacy exact-file grant.
        let scoped = grant["workspace_id"]
            .as_str()
            .is_some_and(|w| !w.is_empty())
            || grant["conversation_id"]
                .as_str()
                .is_some_and(|c| !c.is_empty());
        if !scoped {
            if target_path
                .map(|t| path_within(grant_target, t))
                .unwrap_or(false)
            {
                return Some(grant);
            }
            continue;
        }
        let root = crate::llm_tools::bound_root(
            st,
            grant["workspace_id"].as_str(),
            grant["worktree_id"].as_str(),
        )
        .await;
        match (root, target_path) {
            (Some(root), Some(target)) => {
                if path_within(&root.to_string_lossy(), target) {
                    return Some(grant);
                }
            }
            // No resolvable root (conversation-only grant) or a
            // path-less call: capability+scope is the grant.
            _ => return Some(grant),
        }
    }
    None
}

/// Per-run translation state for ACP session/update -> AG-UI.
#[derive(Default)]
pub struct UpdateState {
    pub text_started: bool,
    pub reasoning_started: bool,
    /// Round counters + current AG-UI segment ids. Each
    /// text/reasoning round separated by a tool boundary is a
    /// distinct segment (`<message>:t2`, `<message>:r2`, …):
    /// the runtime merges deltas by messageId, so reusing the
    /// base id for every round concatenated them live into
    /// one part/paragraph while reload kept separate parts
    /// (LI 2026-12-29 live/reload parity).
    text_segment: usize,
    reasoning_segment: usize,
    text_message_id: String,
    reasoning_message_id: String,
    pub text_acc: String,
    /// Ordered assistant-ui-shaped parts ({type:text|reasoning|tool-call|
    /// data,...}) accumulated for durable persistence in
    /// messages.parts_json, so reload hydrates reasoning/tool/approval
    /// rendering exactly as streamed (LI 2026-12-24).
    pub parts: Vec<Value>,
    /// toolCallId -> (title, kind, result already emitted)
    tools: HashMap<String, (String, String, bool)>,
    /// toolCallId -> (title, kind) known from a parked approval, so a
    /// resume run's orphan tool_call_update keeps its real label.
    pub known_tools: HashMap<String, (String, String)>,
    /// C2 frontend tools declared by the host for this run
    /// (AG-UI RunAgentInput.tools). The agent calls them through
    /// the raxor-frontend MCP server mid-prompt; a tool_call naming
    /// one is marked `frontend` on the persisted part and otherwise
    /// settles like any agent tool call.
    pub frontend_tools: std::collections::HashSet<String>,
}

impl UpdateState {
    /// Append a text/reasoning delta to the persisted parts and
    /// return the delta to emit live. A new round after a tool
    /// (or data) boundary gets a paragraph break prefix: the
    /// AG-UI runtime merges live deltas by messageId into ONE
    /// part, so without the break every round's narration/
    /// reasoning concatenated into a single paragraph
    /// ("...wire everything together.The missing pieces...")
    /// even though persistence kept separate parts (LI
    /// 2026-12-29). The same prefixed delta is persisted, so
    /// live and reload render identical paragraphs.
    pub(crate) fn push_text_part(&mut self, kind: &str, delta: &str) -> String {
        if let Some(last) = self.parts.last_mut() {
            if last["type"] == kind {
                if let Some(t) = last["text"].as_str().map(|s| s.to_string()) {
                    last["text"] = json!(format!("{t}{delta}"));
                    return delta.to_string();
                }
            }
        }
        let prior = self
            .parts
            .iter()
            .rev()
            .find(|p| p["type"] == kind)
            .and_then(|p| p["text"].as_str())
            .unwrap_or("");
        let delta = if prior.trim().is_empty() || delta.starts_with("\n\n") {
            delta.to_string()
        } else if prior.ends_with("\n\n") {
            delta.trim_start_matches([' ', '\t']).to_string()
        } else if prior.ends_with('\n') || delta.starts_with('\n') {
            format!("\n{}", delta.trim_start_matches([' ', '\t']))
        } else {
            format!("\n\n{}", delta.trim_start_matches([' ', '\t']))
        };
        self.parts.push(json!({"type": kind, "text": delta}));
        delta
    }

    pub(crate) fn upsert_tool_part(&mut self, tc: &str, name: &str, args: &Value) {
        if let Some(part) = self
            .parts
            .iter_mut()
            .find(|p| p["type"] == "tool-call" && p["toolCallId"] == tc)
        {
            part["toolName"] = json!(name);
            part["args"] = args.clone();
            part["argsText"] = json!(args.to_string());
            return;
        }
        self.parts.push(json!({"type":"tool-call","toolCallId":tc,
            "toolName":name,"args":args,"argsText":args.to_string()}));
    }

    pub(crate) fn set_tool_result(&mut self, tc: &str, content: &str, failed: bool) {
        if let Some(part) = self
            .parts
            .iter_mut()
            .find(|p| p["type"] == "tool-call" && p["toolCallId"] == tc)
        {
            part["result"] = json!(content);
            if part["args"].is_object() {
                part["args"]["status"] = json!(if failed { "failed" } else { "completed" });
                part["argsText"] = json!(part["args"].to_string());
            }
            if failed {
                part["isError"] = json!(true);
            }
        }
    }

    /// Record a CUSTOM/data part (approval notes) for persistence; the
    /// live CUSTOM event is emitted by the caller.
    pub fn push_data_part(&mut self, name: &str, data: Value) {
        self.parts
            .push(json!({"type":"data","name":name,"data":data}));
    }
}

impl UpdateState {
    fn segment_id(base: &str, kind: &str, segment: usize) -> String {
        if segment <= 1 {
            base.to_string()
        } else {
            format!("{base}:{kind}{segment}")
        }
    }
    /// Open the next text segment if none is open; returns
    /// (segment id, START event if newly opened).
    fn open_text(&mut self, message_id: &str) -> (String, Option<Value>) {
        if self.text_started {
            return (self.text_message_id.clone(), None);
        }
        self.text_started = true;
        self.text_segment += 1;
        self.text_message_id = Self::segment_id(message_id, "t", self.text_segment);
        let id = self.text_message_id.clone();
        (
            id.clone(),
            Some(json!({"type":"TEXT_MESSAGE_START","messageId":id,
                "role":"assistant"})),
        )
    }
    fn open_reasoning(&mut self, message_id: &str) -> (String, Vec<Value>) {
        if self.reasoning_started {
            return (self.reasoning_message_id.clone(), Vec::new());
        }
        self.reasoning_started = true;
        self.reasoning_segment += 1;
        self.reasoning_message_id = Self::segment_id(message_id, "r", self.reasoning_segment);
        let id = self.reasoning_message_id.clone();
        (
            id.clone(),
            vec![
                json!({"type":"REASONING_START","messageId":id}),
                json!({"type":"REASONING_MESSAGE_START","messageId":id,
                    "role":"reasoning"}),
            ],
        )
    }
    fn close_text(&mut self, ev: &mut Vec<Value>) {
        if self.text_started {
            self.text_started = false;
            ev.push(json!({"type":"TEXT_MESSAGE_END",
                "messageId":self.text_message_id}));
        }
    }
    fn close_reasoning(&mut self, ev: &mut Vec<Value>) {
        if self.reasoning_started {
            self.reasoning_started = false;
            ev.push(json!({"type":"REASONING_MESSAGE_END",
                "messageId":self.reasoning_message_id}));
            ev.push(json!({"type":"REASONING_END",
                "messageId":self.reasoning_message_id}));
        }
    }
    /// Tool boundary: close both rounds so the next
    /// text/reasoning round opens a fresh segment.
    fn close_rounds(&mut self, ev: &mut Vec<Value>) {
        self.close_reasoning(ev);
        self.close_text(ev);
    }
    /// Close open text/reasoning streams; returns events to emit.
    pub fn finish(&mut self, _message_id: &str) -> Vec<Value> {
        let mut ev = Vec::new();
        self.close_rounds(&mut ev);
        ev
    }
}

trait IfEmptyThen {
    fn if_empty_then(self, f: impl FnOnce() -> String) -> String;
}
impl IfEmptyThen for String {
    fn if_empty_then(self, f: impl FnOnce() -> String) -> String {
        if self.is_empty() {
            f()
        } else {
            self
        }
    }
}
fn content_text(block: &Value) -> String {
    match block["type"].as_str().unwrap_or("") {
        "text" => block["text"].as_str().unwrap_or("").to_string(),
        "resource_link" => block["uri"].as_str().unwrap_or("").to_string(),
        "resource" => block["resource"]["text"].as_str().unwrap_or("").to_string(),
        "image" | "audio" => format!("[{} content]", block["type"].as_str().unwrap_or("media")),
        _ => block["text"].as_str().unwrap_or("").to_string(),
    }
}

/// Flatten ACP ToolCallContent[] (content/diff/terminal/session) to text.
fn tool_content_text(content: &Value) -> String {
    let Some(items) = content.as_array() else {
        return String::new();
    };
    let mut parts = Vec::new();
    for item in items {
        match item["type"].as_str().unwrap_or("") {
            "content" => parts.push(content_text(&item["content"])),
            "diff" => {
                let path = item["path"].as_str().unwrap_or("file");
                let mut d = format!("--- {path}\n+++ {path}\n");
                if let Some(old) = item["oldText"].as_str() {
                    for l in old.lines() {
                        d.push_str(&format!("-{l}\n"));
                    }
                }
                if let Some(new) = item["newText"].as_str() {
                    for l in new.lines() {
                        d.push_str(&format!("+{l}\n"));
                    }
                }
                parts.push(d);
            }
            "terminal" => parts.push(format!(
                "[terminal {}]",
                item["terminalId"].as_str().unwrap_or("")
            )),
            "session" => parts.push("[subagent session]".to_string()),
            _ => {}
        }
    }
    parts
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Fold one ACP session/update into the accumulated session state
/// ({plan, acp:{availableCommands,currentModeId,modes,configOptions,
/// sessionInfo,usage,notice,compaction,subagents,lastUpdate}}).
/// Pure; unit-tested. Notice gets a monotonic seq so the UI can toast
/// each new notice exactly once.
/// Append a human-readable entry to the persistent session-activity
/// log (acp.activity, bounded to the last 100, consecutive duplicates
/// collapsed). Session updates must remain VISIBLE as a record — not
/// spec-sheet cards, not vanished into state only (LI 2026-12-24) —
/// in addition to their mapped elements (title/usage/commands/mode).
fn push_activity(state: &mut Value, kind: &str, text: String) {
    if text.is_empty() {
        return;
    }
    if !state["acp"]["activity"].is_array() {
        state["acp"]["activity"] = json!([]);
    }
    let log = state["acp"]["activity"].as_array_mut().unwrap();
    if log.last().map(|e| e["text"].as_str()) == Some(Some(text.as_str())) {
        return;
    }
    let seq = log.last().and_then(|e| e["seq"].as_i64()).unwrap_or(0) + 1;
    log.push(json!({"seq": seq, "at": now_rfc3339(), "kind": kind, "text": text}));
    if log.len() > 100 {
        let drop = log.len() - 100;
        log.drain(..drop);
    }
}

fn fmt_tokens(n: i64) -> String {
    if n >= 1000 {
        format!("{}k", (n as f64 / 1000.0).round() as i64)
    } else {
        n.to_string()
    }
}

/// prompt_suggestions_update -> plain [{title?,prompt,description?,
/// confidence?}] for Recommendation card / suggestion chips.
pub fn normalize_suggestions(upd: &Value) -> Vec<Value> {
    let raw = upd["suggestions"]
        .as_array()
        .cloned()
        .or_else(|| upd["promptSuggestions"].as_array().cloned())
        .unwrap_or_default();
    raw.iter()
        .filter_map(|it| {
            if let Some(t) = it.as_str() {
                Some(json!({"prompt": t}))
            } else {
                // Real (unstable) shape: prompt is a ContentBlock list.
                let prompt_owned;
                let prompt = match it["prompt"].as_str().or(it["text"].as_str()) {
                    Some(p) => p,
                    None => {
                        prompt_owned = it["prompt"].as_array().map(|blocks| {
                            blocks
                                .iter()
                                .map(content_text)
                                .collect::<Vec<_>>()
                                .join(" ")
                        })?;
                        if prompt_owned.is_empty() {
                            return None;
                        }
                        &prompt_owned
                    }
                };
                Some(json!({"title": it["title"], "prompt": prompt,
                        "description": it["description"],
                        "confidence": it["confidence"]}))
            }
        })
        .collect()
}

/// Normalize configOptions from agent shape variants (array, or
/// id-keyed object map) to the array the UI folds. Empty -> None so
/// a partial update never blanks known options.
pub fn normalize_config_options(v: &Value) -> Option<Value> {
    if let Some(a) = v.as_array().filter(|a| !a.is_empty()) {
        return Some(Value::Array(a.clone()));
    }
    if let Some(obj) = v.as_object().filter(|o| !o.is_empty()) {
        let arr: Vec<Value> = obj
            .iter()
            .map(|(id, val)| {
                let mut o = if val.is_object() {
                    val.clone()
                } else {
                    json!({"currentValue": val})
                };
                if o["id"].is_null() {
                    o["id"] = json!(id);
                }
                o
            })
            .collect();
        return Some(Value::Array(arr));
    }
    None
}

/// Seed folded state from a session/new|load|resume response,
/// tolerating shape variants (modes object or bare array,
/// configOptions array or map, nested under `session`).
pub fn seed_setup_state(state: &mut Value, setup_resp: &Value) {
    if !state["acp"].is_object() {
        state["acp"] = json!({});
    }
    let root = if setup_resp["modes"].is_null()
        && setup_resp["configOptions"].is_null()
        && setup_resp["session"].is_object()
    {
        &setup_resp["session"]
    } else {
        setup_resp
    };
    if root["modes"].is_object() {
        if root["modes"]["availableModes"].is_array() {
            state["acp"]["modes"] = root["modes"]["availableModes"].clone();
        }
        if !root["modes"]["currentModeId"].is_null() {
            state["acp"]["currentModeId"] = root["modes"]["currentModeId"].clone();
        }
    } else if root["modes"].is_array() {
        state["acp"]["modes"] = root["modes"].clone();
    }
    if root["availableModes"].is_array() {
        state["acp"]["modes"] = root["availableModes"].clone();
    }
    if !root["currentModeId"].is_null() {
        state["acp"]["currentModeId"] = root["currentModeId"].clone();
    }
    if let Some(opts) = normalize_config_options(&root["configOptions"]) {
        state["acp"]["configOptions"] = opts;
    }
}

pub fn fold_session_update(state: &mut Value, upd: &Value) {
    if !state.is_object() {
        *state = json!({"plan": [], "acp": {}});
    }
    if !state["acp"].is_object() {
        state["acp"] = json!({});
    }
    match upd["sessionUpdate"].as_str().unwrap_or("") {
        "plan" => {
            // Partial/empty plan updates never blank a known plan;
            // only plan_removed clears it.
            if upd["entries"]
                .as_array()
                .map(|a| !a.is_empty())
                .unwrap_or(false)
            {
                state["plan"] = upd["entries"].clone();
            }
        }
        "plan_update" => {
            // PlanUpdate {plan:{entries:[...]}} or bare entries.
            let entries = if upd["plan"]["entries"].is_array() {
                upd["plan"]["entries"].clone()
            } else {
                upd["entries"].clone()
            };
            if entries.as_array().map(|a| !a.is_empty()).unwrap_or(false) {
                state["plan"] = entries;
            }
        }
        "plan_removed" => state["plan"] = json!([]),
        "available_commands_update" => {
            if let Some(cmds) = upd["availableCommands"]
                .as_array()
                .filter(|a| !a.is_empty())
            {
                let n = cmds.len();
                state["acp"]["availableCommands"] = upd["availableCommands"].clone();
                push_activity(state, "commands", format!("{n} commands available"));
            }
        }
        "current_mode_update" => {
            if let Some(mode) = upd["currentModeId"].as_str() {
                state["acp"]["currentModeId"] = upd["currentModeId"].clone();
                push_activity(state, "mode", format!("Mode: {mode}"));
            }
        }
        "config_option_update" => {
            if let Some(opts) = normalize_config_options(&upd["configOptions"]) {
                state["acp"]["configOptions"] = opts.clone();
                let summary: Vec<String> = opts
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|o| {
                        let name = o["name"].as_str().or(o["id"].as_str())?;
                        let value = o["kind"]["currentValue"]
                            .as_str()
                            .or(o["currentValue"].as_str())?;
                        Some(format!("{name}: {value}"))
                    })
                    .collect();
                if !summary.is_empty() {
                    push_activity(state, "config", summary.join(" · "));
                }
            }
        }
        "session_info_update" => {
            // Merge: a partial update (e.g. only updatedAt) must not
            // blank the known title.
            if !state["acp"]["sessionInfo"].is_object() {
                state["acp"]["sessionInfo"] = json!({});
            }
            if let (Some(dst), Some(src)) =
                (state["acp"]["sessionInfo"].as_object_mut(), upd.as_object())
            {
                for (k, v) in src {
                    if !v.is_null() && v != "" {
                        dst.insert(k.clone(), v.clone());
                    }
                }
            }
            if let Some(title) = upd["title"].as_str().filter(|t| !t.is_empty()) {
                push_activity(state, "title", format!("Title updated: {title}"));
            }
        }
        "usage_update" => {
            if !state["acp"]["usage"].is_object() {
                state["acp"]["usage"] = json!({});
            }
            for key in ["used", "size", "cost"] {
                if !upd[key].is_null() {
                    state["acp"]["usage"][key] = upd[key].clone();
                }
            }
            let used = state["acp"]["usage"]["used"].as_i64();
            let size = state["acp"]["usage"]["size"].as_i64();
            if let (Some(used), Some(size)) = (used, size.filter(|s| *s > 0)) {
                let pct = (used as f64 / size as f64 * 100.0).round() as i64;
                push_activity(
                    state,
                    "usage",
                    format!("Usage {}/{size} ({pct}%)", fmt_tokens(used))
                        .replace(&format!("/{size}"), &format!("/{}", fmt_tokens(size))),
                );
            }
        }
        "notice" => {
            let seq = state["acp"]["notice"]["seq"].as_i64().unwrap_or(0) + 1;
            let mut n = upd.clone();
            n["seq"] = json!(seq);
            state["acp"]["notice"] = n;
            if let Some(title) = upd["title"].as_str().filter(|t| !t.is_empty()) {
                let desc = upd["description"].as_str().unwrap_or("");
                push_activity(
                    state,
                    "notice",
                    if desc.is_empty() {
                        format!("Notice: {title}")
                    } else {
                        format!("Notice: {title} — {desc}")
                    },
                );
            }
        }
        "compaction_update" | "compaction_summary_chunk" => {
            state["acp"]["compaction"] = upd.clone();
            if let Some(status) = upd["status"].as_str() {
                push_activity(state, "compaction", format!("Context compaction {status}"));
            }
        }
        "subagent_update" => {
            if !state["acp"]["subagents"].is_object() {
                state["acp"]["subagents"] = json!({});
            }
            let id = upd["sessionId"].as_str().unwrap_or("").to_string();
            if !id.is_empty() {
                // Patch semantics: omitted fields keep previous values.
                let prev = state["acp"]["subagents"][&id].clone();
                let mut merged = if prev.is_object() { prev } else { json!({}) };
                if let (Some(m), Some(u)) = (merged.as_object_mut(), upd.as_object()) {
                    for (k, v) in u {
                        m.insert(k.clone(), v.clone());
                    }
                }
                state["acp"]["subagents"][&id] = merged;
            }
        }
        "prompt_suggestions_update" => {
            // Normalize to a plain list of {title?, prompt} for the
            // Recommendation card / suggestion chips.
            let list = normalize_suggestions(upd);
            if !list.is_empty() {
                state["acp"]["promptSuggestions"] = json!(list);
            }
        }
        "session_message" | "session_message_chunk" => {
            // Child transcript for Task card: append extracted text to
            // the subagent's transcript (bounded). Shape-tolerant: ACP
            // session_message carries sessionId + message/content.
            let id = upd["sessionId"]
                .as_str()
                .or(upd["senderSessionId"].as_str())
                .or(upd["message"]["sessionId"].as_str())
                .unwrap_or("");
            let text = content_text(&upd["content"])
                .if_empty_then(|| content_text(&upd["message"]["content"]))
                .if_empty_then(|| upd["message"]["text"].as_str().unwrap_or("").to_string())
                .if_empty_then(|| upd["text"].as_str().unwrap_or("").to_string());
            if !id.is_empty() && !text.is_empty() {
                if !state["acp"]["subagents"].is_object() {
                    state["acp"]["subagents"] = json!({});
                }
                let role = upd["message"]["role"]
                    .as_str()
                    .or(upd["role"].as_str())
                    .unwrap_or("assistant");
                let sub = &mut state["acp"]["subagents"][id];
                if !sub.is_object() {
                    *sub = json!({"sessionId": id});
                }
                if !sub["transcript"].is_array() {
                    sub["transcript"] = json!([]);
                }
                let tr = sub["transcript"].as_array_mut().unwrap();
                tr.push(json!({"role": role, "text": text}));
                if tr.len() > 50 {
                    let d = tr.len() - 50;
                    tr.drain(..d);
                }
            }
        }
        "raxor_data_part" => {
            // B8/C3 producer part: valid parts render from the
            // persisted message part, so state keeps only a marker +
            // activity line; malformed/unknown degrades to state-only.
            let parts = crate::dataparts::extract_data_parts(upd);
            let valid: Vec<&(String, Value)> = parts
                .iter()
                .filter(|(name, data)| crate::dataparts::validate_data_part(name, data).is_ok())
                .collect();
            if valid.is_empty() {
                state["acp"]["lastUpdate"] = upd.clone();
            } else {
                for (name, _) in valid {
                    state["acp"]["lastDataPart"] = json!(name);
                    push_activity(state, "data_part", format!("Data part: {name}"));
                }
            }
        }
        "agent_message_chunk"
        | "agent_thought_chunk"
        | "user_message_chunk"
        | "tool_call"
        | "tool_call_update" => {}
        _ => state["acp"]["lastUpdate"] = upd.clone(),
    }
}

/// Reattach snapshot/coalescing (LI 2026-12-28, snapshot
/// 2026-12-30): replaying every persisted delta from seq:0
/// re-renders the whole run on the main thread after reload —
/// composer/tooltip dead for ~20s on a 57-tool-call run, Chrome
/// kill-page prompt. Coalesce one replay batch into a snapshot
/// with identical final parts/state:
/// - text/reasoning/tool-arg deltas merge by id (not only when
///   adjacent), keeping first-occurrence order;
/// - superseded STATE_DELTA (same paths) keep only the latest;
///   a STATE_SNAPSHOT supersedes earlier state events;
/// - transient CUSTOM heartbeats (raxor.prefill) keep only the
///   latest — every other CUSTOM (approval, compaction, steer,
///   artifact, sources, ...) is preserved verbatim;
/// - lifecycle/order otherwise preserved. Read-only transform:
///   persisted events/messages are never modified, and Continue
///   (new run, context from DB rows) does not use this path.
pub fn coalesce_replay(events: Vec<(i64, String, Value)>) -> Vec<(i64, String, Value)> {
    use std::collections::HashMap;
    let mut out: Vec<Option<(i64, String, Value)>> = Vec::new();
    let mut delta_at: HashMap<String, usize> = HashMap::new();
    let mut state_at: HashMap<String, usize> = HashMap::new();
    let mut prefill_at: Option<usize> = None;
    for (seq, kind, payload) in events {
        let ty = payload["type"].as_str().unwrap_or("").to_string();
        match ty.as_str() {
            "TEXT_MESSAGE_CONTENT" | "REASONING_MESSAGE_CONTENT" | "TOOL_CALL_ARGS" => {
                let id_key = if ty == "TOOL_CALL_ARGS" {
                    "toolCallId"
                } else {
                    "messageId"
                };
                let id = payload[id_key].as_str().unwrap_or("").to_string();
                if !id.is_empty() {
                    let key = format!("{ty}:{id}");
                    if let Some(&idx) = delta_at.get(&key) {
                        if let Some(entry) = out[idx].as_mut() {
                            if let (Some(existing), Some(extra)) = (
                                entry.2["delta"].as_str().map(str::to_string),
                                payload["delta"].as_str(),
                            ) {
                                entry.2["delta"] = json!(format!("{existing}{extra}"));
                                entry.0 = seq;
                                continue;
                            }
                        }
                    }
                    delta_at.insert(key, out.len());
                }
            }
            "STATE_DELTA" => {
                let paths: Vec<String> = payload["delta"]
                    .as_array()
                    .map(|ops| {
                        ops.iter()
                            .filter_map(|op| op["path"].as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                if !paths.is_empty() {
                    let key = paths.join("\u{1}");
                    if let Some(&idx) = state_at.get(&key) {
                        out[idx] = None;
                    }
                    state_at.insert(key, out.len());
                }
            }
            "STATE_SNAPSHOT" => {
                for entry in out.iter_mut() {
                    if matches!(
                        entry.as_ref().map(|e| e.2["type"].as_str()),
                        Some(Some("STATE_DELTA" | "STATE_SNAPSHOT"))
                    ) {
                        *entry = None;
                    }
                }
                state_at.clear();
            }
            "CUSTOM" if payload["name"].as_str() == Some("raxor.prefill") => {
                if let Some(idx) = prefill_at.take() {
                    out[idx] = None;
                }
                prefill_at = Some(out.len());
            }
            _ => {}
        }
        out.push(Some((seq, kind, payload)));
    }
    out.into_iter().flatten().collect()
}

fn state_delta(path: &str, value: Value) -> Value {
    json!({"type":"STATE_DELTA","delta":[{"op":"add","path":path,"value":value}]})
}

/// Translate one ACP v1 `session/update` (schema: agent-client-protocol
/// 5.10 / schema 1.26.1 `SessionUpdate`, tagged `sessionUpdate`) into
/// AG-UI events. Only message/thought/tool variants enter the message
/// stream; plan/commands/mode/config/info/usage/notice/compaction and
/// unknown variants become STATE_DELTA under /acp (never fake tool
/// cards — that was the "acp.session_update" spam bug: CUSTOM events
/// render as tool-call parts in @assistant-ui/react-ag-ui).
pub fn translate_update(upd: &Value, message_id: &str, st: &mut UpdateState) -> Vec<Value> {
    let mut ev = translate_update_inner(upd, message_id, st);
    // B8/C3 typed data parts (agent `raxor_data_part` update or tool
    // `_meta` payload): server-validated against the static allowlist
    // in dataparts.rs. Valid -> CUSTOM event + persisted data part;
    // unknown/malformed/oversize -> state-only, never rendered.
    // RAXOR never fabricates these payloads.
    for (name, data) in crate::dataparts::extract_data_parts(upd) {
        match crate::dataparts::validate_data_part(&name, &data) {
            Ok(normalized) => {
                st.push_data_part(&name, normalized.clone());
                ev.push(json!({"type":"CUSTOM","name":name,"value":normalized}));
            }
            Err(reason) => {
                eprintln!("raxor: data part {name:?} rejected ({reason}) -> state");
                ev.push(state_delta("/acp/lastUpdate", upd.clone()));
            }
        }
    }
    ev
}

fn translate_update_inner(upd: &Value, message_id: &str, st: &mut UpdateState) -> Vec<Value> {
    let mut ev = Vec::new();
    match upd["sessionUpdate"].as_str().unwrap_or("") {
        "agent_message_chunk" => {
            let delta = content_text(&upd["content"]);
            if delta.is_empty() {
                return ev;
            }
            st.close_reasoning(&mut ev);
            let (segment_id, start) = st.open_text(message_id);
            if let Some(start) = start {
                ev.push(start);
            }
            let delta = st.push_text_part("text", &delta);
            st.text_acc.push_str(&delta);
            ev.push(json!({"type":"TEXT_MESSAGE_CONTENT","messageId":segment_id,"delta":delta}));
        }
        "agent_thought_chunk" => {
            let delta = content_text(&upd["content"]);
            if delta.is_empty() {
                return ev;
            }
            st.close_text(&mut ev);
            let (segment_id, start) = st.open_reasoning(message_id);
            ev.extend(start);
            let delta = st.push_text_part("reasoning", &delta);
            ev.push(
                json!({"type":"REASONING_MESSAGE_CONTENT","messageId":segment_id,"delta":delta}),
            );
        }
        "tool_call" => {
            // Round boundary: next thought/narration is a new
            // segment, not a continuation of the merged part.
            st.close_rounds(&mut ev);
            let tc = upd["toolCallId"].as_str().unwrap_or("").to_string();
            let title = upd["title"].as_str().unwrap_or("Tool call").to_string();
            let kind = upd["kind"].as_str().unwrap_or("other").to_string();
            let name = upd["name"]
                .as_str()
                .filter(|n| !n.is_empty())
                .unwrap_or(&title)
                .to_string();
            st.tools
                .insert(tc.clone(), (title.clone(), kind.clone(), false));
            // Args carry title/kind/status so the UI timeline can label
            // the step without a second channel.
            let mut args = json!({"title":title,"kind":kind,
                "status":upd["status"].as_str().unwrap_or("pending")});
            // C2: host-declared frontend tool, called by the agent
            // through the raxor-frontend MCP server; execution
            // happens in the browser host (mutating tools confirm
            // there first) and the result returns to the agent
            // mid-prompt, so this settles like any tool call. Args
            // on the wire are the raw arguments object; the
            // persisted part carries the frontend marker.
            let is_frontend = st.frontend_tools.contains(&name);
            if is_frontend && upd["rawInput"].is_object() {
                args = upd["rawInput"].clone();
            }
            if !upd["rawInput"].is_null() {
                args["input"] = upd["rawInput"].clone();
            }
            if let Some(locs) = upd["locations"].as_array() {
                if !locs.is_empty() {
                    args["locations"] = json!(locs);
                }
            }
            st.upsert_tool_part(&tc, &name, &args);
            if is_frontend {
                if let Some(part) = st
                    .parts
                    .iter_mut()
                    .find(|p| p["type"] == "tool-call" && p["toolCallId"] == tc.as_str())
                {
                    part["frontend"] = json!(true);
                }
            }
            ev.push(json!({"type":"TOOL_CALL_START","toolCallId":tc,
                "toolCallName":name,"parentMessageId":message_id}));
            ev.push(json!({"type":"TOOL_CALL_ARGS","toolCallId":tc,"delta":args.to_string()}));
            ev.push(json!({"type":"TOOL_CALL_END","toolCallId":tc}));
            // A tool_call may already be terminal with content.
            if matches!(upd["status"].as_str(), Some("completed" | "failed")) {
                if let Some(t) = st.tools.get_mut(&tc) {
                    t.2 = true;
                }
                let content = tool_content_text(&upd["content"]);
                st.set_tool_result(&tc, &content, upd["status"] == "failed");
                let mut result_ev = json!({"type":"TOOL_CALL_RESULT","messageId":new_id(),
                    "toolCallId":tc,"content":content,
                    "role":"tool"});
                if upd["status"] == "failed" {
                    result_ev["error"] = json!(content);
                }
                ev.push(result_ev);
            }
        }
        "tool_call_update" => {
            let tc = upd["toolCallId"].as_str().unwrap_or("").to_string();
            // Update for a call we never saw start (e.g. resumed run):
            // synthesize the start so the UI has a labelled step.
            if !st.tools.contains_key(&tc) {
                st.close_rounds(&mut ev);
                let known = st.known_tools.get(&tc);
                let title = upd["title"]
                    .as_str()
                    .map(|t| t.to_string())
                    .or_else(|| known.map(|k| k.0.clone()))
                    .unwrap_or_else(|| "Tool call".to_string());
                let kind = upd["kind"]
                    .as_str()
                    .map(|t| t.to_string())
                    .or_else(|| known.map(|k| k.1.clone()))
                    .unwrap_or_else(|| "other".to_string());
                st.tools
                    .insert(tc.clone(), (title.clone(), kind.clone(), false));
                let args = json!({"title":title,"kind":kind,
                    "status":upd["status"].as_str().unwrap_or("in_progress")});
                st.upsert_tool_part(&tc, &title, &args);
                ev.push(json!({"type":"TOOL_CALL_START","toolCallId":tc,
                    "toolCallName":title,"parentMessageId":message_id}));
                ev.push(json!({"type":"TOOL_CALL_ARGS","toolCallId":tc,
                    "delta":args.to_string()}));
                ev.push(json!({"type":"TOOL_CALL_END","toolCallId":tc}));
            }
            if matches!(upd["status"].as_str(), Some("completed" | "failed")) {
                let already = st.tools.get(&tc).map(|t| t.2).unwrap_or(false);
                if !already {
                    if let Some(t) = st.tools.get_mut(&tc) {
                        t.2 = true;
                    }
                    let mut content = tool_content_text(&upd["content"]);
                    if content.is_empty() && !upd["rawOutput"].is_null() {
                        content = match &upd["rawOutput"] {
                            Value::String(s) => s.clone(),
                            v => v.to_string(),
                        };
                    }
                    if upd["status"] == "failed" && content.is_empty() {
                        content = "Tool call failed.".to_string();
                    }
                    st.set_tool_result(&tc, &content, upd["status"] == "failed");
                    let mut result_ev = json!({"type":"TOOL_CALL_RESULT","messageId":new_id(),
                        "toolCallId":tc,"content":content,"role":"tool"});
                    if upd["status"] == "failed" {
                        result_ev["error"] = json!(content);
                    }
                    ev.push(result_ev);
                }
            }
            // Non-terminal updates (pending/in_progress, title/content
            // refresh) need no AG-UI event; the step stays "running"
            // until its result lands.
        }
        "plan" => ev.push(state_delta("/plan", upd["entries"].clone())),
        "plan_update" => {
            let entries = if upd["plan"]["entries"].is_array() {
                upd["plan"]["entries"].clone()
            } else {
                upd["entries"].clone()
            };
            if entries.is_array() {
                ev.push(state_delta("/plan", entries));
            }
        }
        "plan_removed" => ev.push(state_delta("/plan", json!([]))),
        "available_commands_update" => ev.push(state_delta(
            "/acp/availableCommands",
            upd["availableCommands"].clone(),
        )),
        "current_mode_update" => ev.push(state_delta(
            "/acp/currentModeId",
            upd["currentModeId"].clone(),
        )),
        "config_option_update" => ev.push(state_delta(
            "/acp/configOptions",
            upd["configOptions"].clone(),
        )),
        "session_info_update" => ev.push(state_delta("/acp/sessionInfo", upd.clone())),
        "usage_update" => ev.push(state_delta(
            "/acp/usage",
            json!({
            "used": upd["used"], "size": upd["size"], "cost": upd["cost"]}),
        )),
        "notice" => {
            // seq is stamped by fold_session_update in the snapshot; the
            // delta carries a content key so the UI toasts once per notice.
            let mut n = upd.clone();
            n["key"] = json!(format!(
                "{}|{}",
                upd["title"].as_str().unwrap_or(""),
                upd["description"].as_str().unwrap_or("")
            ));
            ev.push(state_delta("/acp/notice", n));
        }
        "compaction_update" | "compaction_summary_chunk" => {
            ev.push(state_delta("/acp/compaction", upd.clone()))
        }
        "subagent_update" => {
            ev.push(state_delta("/acp/subagentUpdate", upd.clone()));
            // Per-id map delta: sibling sub-agents must survive
            // STATE_DELTA coalescing (same-path supersede) so the
            // UI can fold them into one TaskGroup (LI 2026-12-29).
            if let Some(id) = upd["sessionId"].as_str().filter(|id| !id.is_empty()) {
                let escaped = id.replace('~', "~0").replace('/', "~1");
                ev.push(state_delta(
                    &format!("/acp/subagents/{escaped}"),
                    upd.clone(),
                ));
            }
        }
        "session_message" | "session_message_chunk" => {
            ev.push(state_delta("/acp/sessionMessage", upd.clone()))
        }
        "prompt_suggestions_update" => ev.push(state_delta(
            "/acp/promptSuggestions",
            json!(normalize_suggestions(upd)),
        )),
        "user_message_chunk" => {} // echo of our own prompt; already shown
        // Producer data part: handled (validated) in translate_update.
        "raxor_data_part" => {}
        other => {
            // compaction_*, subagent_update, session_message*, future
            // variants: state only, logged, never a message-stream card.
            eprintln!("raxor: unmapped ACP session/update variant {other:?} -> state");
            ev.push(state_delta("/acp/lastUpdate", upd.clone()));
        }
    }
    ev
}

async fn emit_update(emitter: &RunEmitter, upd: &Value, message_id: &str, st: &mut UpdateState) {
    for event in translate_update(upd, message_id, st) {
        emitter.emit(event).await;
    }
}

/// Push the folded session-activity log live (ingest folds before
/// broadcast, so handle state already includes this update).
async fn emit_activity(emitter: &RunEmitter, handle: &Arc<AcpHandle>) {
    let activity = handle.session_state.lock().await["acp"]["activity"].clone();
    if activity.is_array() {
        emitter.emit(state_delta("/acp/activity", activity)).await;
    }
}

/// Persist (or update) an assistant message so history hydration and
/// feedback have a durable row keyed by the AG-UI message id. Parts
/// (reasoning/tool/data) persist alongside text: reload restores the
/// full rendered conversation, not just the prose.
/// C1 branch context for one run: which branch it belongs to, the
/// user message the assistant answers (its parent in the message
/// tree), the edited-from original when this run is a fork, and how
/// the branch ACP session was established.
#[derive(Clone, Default)]
pub struct BranchContext {
    pub branch_id: String,
    /// Parent of the prompt user message in the message tree.
    pub prompt_parent_message_id: Option<String>,
    /// User message the assistant answers (assistant's parent).
    pub parent_message_id: Option<String>,
    pub edited_from_message_id: Option<String>,
    pub session_mode: Option<String>,
    pub note: Option<Value>,
}

async fn persist_assistant_message(
    st: &AppState,
    conversation_id: &str,
    run_id: &str,
    message_id: &str,
    text: &str,
    parts: &[Value],
    branch: &BranchContext,
) {
    if text.is_empty() && parts.is_empty() {
        return;
    }
    // Same message_id across park/resume: merge with what is already
    // persisted instead of replacing it with the continuation only.
    let (text, parts) = match fetch_one(
        &st.pool,
        "SELECT content_json, parts_json FROM messages WHERE id=?",
        &[json!(message_id)],
    )
    .await
    .ok()
    .flatten()
    {
        Some(existing) => {
            let old_text = existing["content_json"]["text"]
                .as_str()
                .unwrap_or("")
                .to_string();
            let merged_text = if old_text.is_empty() || text.starts_with(&old_text) {
                text.to_string()
            } else {
                format!("{old_text}{text}")
            };
            let mut merged_parts = existing["parts_json"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            for part in parts {
                // Tool-call parts: continuation result wins.
                if part["type"] == "tool-call" {
                    if let Some(slot) = merged_parts
                        .iter_mut()
                        .find(|p| p["type"] == "tool-call" && p["toolCallId"] == part["toolCallId"])
                    {
                        *slot = part.clone();
                        continue;
                    }
                }
                merged_parts.push(part.clone());
            }
            (merged_text, merged_parts)
        }
        None => (text.to_string(), parts.to_vec()),
    };
    let branch_id = if branch.branch_id.is_empty() {
        MAIN_BRANCH
    } else {
        branch.branch_id.as_str()
    };
    let _ = execute(&st.pool,
        "INSERT INTO messages (id,conversation_id,run_id,role,content_json,parts_json,sequence,parent_message_id,branch_id,created_at) \
         VALUES (?,?,?,'assistant',?,?,(SELECT COALESCE(MAX(sequence),0)+1 FROM messages WHERE conversation_id=?),?,?,?) \
         ON CONFLICT(id) DO UPDATE SET content_json=excluded.content_json, parts_json=excluded.parts_json, \
           parent_message_id=COALESCE(messages.parent_message_id, excluded.parent_message_id), \
           branch_id=COALESCE(messages.branch_id, excluded.branch_id)",
        &[json!(message_id), json!(conversation_id), json!(run_id),
          json!(json!({"text": text}).to_string()),
          json!(Value::Array(parts).to_string()),
          json!(conversation_id),
          branch.parent_message_id.clone().map(|v| json!(v)).unwrap_or(Value::Null),
          json!(branch_id),
          json!(now_rfc3339())]).await;
    // Active head follows the newest assistant message so reload
    // reopens this branch (BranchPicker can still navigate away;
    // the UI persists that selection via PATCH conversation).
    let _ = execute(
        &st.pool,
        "UPDATE conversations SET active_branch_id=?, \
         active_head_message_id=?, updated_at=? WHERE id=?",
        &[
            json!(branch_id),
            json!(message_id),
            json!(now_rfc3339()),
            json!(conversation_id),
        ],
    )
    .await;
}

/// Artifact card source: a completed tool call carrying ACP diff
/// content means the agent produced a file — store newText in the
/// artifact lake and surface a raxor.artifact data part (inline
/// Artifact card with download/preview), not just diff text.
async fn maybe_capture_artifact(
    st: &AppState,
    emitter: &RunEmitter,
    conversation_id: &str,
    upd: &Value,
    upd_state: &mut UpdateState,
) {
    if upd["sessionUpdate"] != "tool_call_update" || upd["status"] != "completed" {
        return;
    }
    let Some(items) = upd["content"].as_array() else {
        return;
    };
    for item in items {
        if item["type"] != "diff" {
            continue;
        }
        let Some(new_text) = item["newText"].as_str() else {
            continue;
        };
        let path = item["path"].as_str().unwrap_or("artifact.txt");
        let filename = path
            .rsplit('/')
            .next()
            .unwrap_or("artifact.txt")
            .chars()
            .filter(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_'))
            .collect::<String>();
        let filename = if filename.is_empty() {
            "artifact.txt".to_string()
        } else {
            filename
        };
        let id = new_id();
        let storage_key = format!(
            "conversations/{conversation_id}/runs/{}/artifacts/{id}/{filename}",
            emitter.run_id
        );
        let dest = st.cfg.lake_dir.join(&storage_key);
        if std::fs::create_dir_all(dest.parent().unwrap()).is_err()
            || std::fs::write(&dest, new_text).is_err()
        {
            continue;
        }
        let now = now_rfc3339();
        let _ = execute(&st.pool,
            "INSERT INTO artifacts (id,conversation_id,run_id,name,storage_key,content_hash,mime_type,byte_size,metadata_json,created_at,updated_at) VALUES (?,?,?,?,?,?,?,?,?,?,?)",
            &[json!(id), json!(conversation_id), json!(emitter.run_id),
              json!(filename), json!(storage_key),
              json!(raxor_core::sha256_hex(new_text.as_bytes())),
              json!("text/plain"), json!(new_text.len() as i64),
              json!(json!({"source":"tool_diff","path":path}).to_string()),
              json!(now), json!(now)]).await;
        let words = new_text.split_whitespace().count();
        let note = json!({"artifactId": id, "name": filename, "path": path,
                          "byteSize": new_text.len(), "words": words});
        upd_state.push_data_part("raxor.artifact", note.clone());
        emitter
            .emit(json!({"type":"CUSTOM","name":"raxor.artifact","value":note}))
            .await;
    }
}

/// Handle one ACP session/request_permission. Returns true when the
/// run parked on a HITL approval (interrupt emitted). Auto-grant only
/// when a scoped grant matches AND the agent offered an allow option;
/// otherwise the human always sees an approval card — a policy denial
/// is never silently answered with an option the agent didn't offer.
#[allow(clippy::too_many_arguments)]
async fn handle_permission_request(
    st: &AppState,
    emitter: &RunEmitter,
    handle: &Arc<AcpHandle>,
    session_record_id: &str,
    conversation_id: &str,
    thread_id: &str,
    msg: &Value,
    message_id: &str,
    upd_state: &mut UpdateState,
) -> bool {
    let run_id = emitter.run_id.clone();
    let params = &msg["params"];
    // A7 nested subagent approval: a permission whose sessionId is not
    // the main ACP session was raised inside a subagent transcript;
    // tag it so the UI answers in the task card, not the main thread.
    let main_session = handle.acp_session_id.lock().await.clone();
    let subagent_session_id = params["sessionId"]
        .as_str()
        .filter(|sid| Some(*sid) != main_session.as_deref())
        .map(|sid| sid.to_string());
    let capability = capability_for_tool(params);
    let target_path = extract_target_path(&params["toolCall"]);
    let command = extract_command(&params["toolCall"]);
    let conv = fetch_one(
        &st.pool,
        "SELECT * FROM conversations WHERE id=?",
        &[json!(conversation_id)],
    )
    .await
    .ok()
    .flatten();
    let workspace_id = conv
        .as_ref()
        .and_then(|c| c["primary_workspace_id"].as_str())
        .map(|w| w.to_string());
    if find_grant(
        st,
        session_record_id,
        Some(conversation_id),
        workspace_id.as_deref(),
        &capability,
        target_path.as_deref(),
        command.as_deref(),
    )
    .await
    .is_some()
    {
        if let Some(option) = choose_permission_option(&params["options"], "allow_once") {
            handle
                .respond(
                    &msg["id"],
                    json!({"outcome":{"outcome":"selected","optionId":option}}),
                )
                .await;
            let note = json!({"capability":capability,
                "toolTitle":params["toolCall"]["title"],
                "targetPath":target_path});
            upd_state.push_data_part("raxor.approval.auto_granted", note.clone());
            emitter
                .emit(json!({"type":"CUSTOM","name":"raxor.approval.auto_granted","value":note}))
                .await;
            return false;
        }
        // Grant exists but agent offered no allow option: fall through
        // to HITL rather than inventing an optionId.
    }
    let approval_id = new_id();
    // Always-Allow scope options/root for the approval card: the
    // user picks exact file/command, directory/pattern,
    // workspace, or capability (see grant_scope_options).
    let grant_root = crate::llm_tools::bound_root(
        st,
        conv.as_ref()
            .and_then(|c| c["primary_workspace_id"].as_str()),
        conv.as_ref()
            .and_then(|c| c["primary_worktree_id"].as_str()),
    )
    .await
    .map(|r| r.to_string_lossy().to_string());
    let _ = execute(&st.pool,
        "INSERT INTO approvals (id,conversation_id,session_id,run_id,tool_call_id,capability,target_json,workspace_id,worktree_id,status,policy_revision,created_at) VALUES (?,?,?,?,?,?,?,?,?,'pending',1,?)",
        &[json!(approval_id), json!(conversation_id), json!(session_record_id),
          json!(run_id), json!(params["toolCall"]["toolCallId"].as_str().unwrap_or("")),
          json!(capability),
          json!(json!({"toolCall": params["toolCall"], "options": params["options"],
                       "path": target_path,
                       "command": command,
                       "grantScope": grant_scope_label(&capability),
                       "grantRoot": grant_root,
                       "defaultGrantScope": default_grant_scope(
                           &capability, target_path.as_deref(),
                           command.as_deref(), grant_root.as_deref()),
                       "scopeOptions": grant_scope_options(
                           &capability, target_path.as_deref(),
                           grant_root.as_deref(), command.as_deref()),
                       "subagentSessionId": subagent_session_id}).to_string()),
          conv.as_ref().map(|c| c["primary_workspace_id"].clone()).unwrap_or(Value::Null),
          conv.as_ref().map(|c| c["primary_worktree_id"].clone()).unwrap_or(Value::Null),
          json!(now_rfc3339())]).await;
    st.acp.lock().await.parked.insert(
        approval_id.clone(),
        ParkedPermission {
            handle: handle.clone(),
            request_id: msg["id"].clone(),
            run_id: run_id.clone(),
            session_record_id: session_record_id.to_string(),
            conversation_id: conversation_id.to_string(),
            message_id: message_id.to_string(),
        },
    );
    move_token(st, &run_id, "waiting_approval", "waiting").await;
    let _ = execute(
        &st.pool,
        "UPDATE runs SET status='waiting_approval' WHERE id=?",
        &[json!(run_id)],
    )
    .await;
    for event in upd_state.finish(message_id) {
        emitter.emit(event).await;
    }
    upd_state.push_data_part(
        "raxor.approval.requested",
        json!({"approvalId":approval_id,"capability":capability,
               "toolTitle":params["toolCall"]["title"],"targetPath":target_path,
               "subagentSessionId":subagent_session_id}),
    );
    emitter
        .emit(json!({"type":"CUSTOM","name":"raxor.approval.requested",
            "value":{"approvalId":approval_id,"capability":capability,
                     "targetPath":target_path,
                     "subagentSessionId":subagent_session_id,
                     "toolCall":params["toolCall"],"options":params["options"]}}))
        .await;
    emitter
        .emit(
            json!({"type":"RUN_FINISHED","threadId":thread_id,"runId":run_id,
            "outcome":{"type":"interrupt","interrupts":[
                {"id":approval_id,"reason":"approval","message":"Approval required",
                 "toolCallId":params["toolCall"]["toolCallId"],
                 "metadata":{"capability":capability,"targetPath":target_path,
                             "subagentSessionId":subagent_session_id,
                             "toolCall":params["toolCall"],
                             "options":params["options"]}}]}}),
        )
        .await;
    true
}

/// Handle one ACP elicitation/create (Option list / Question flow).
/// Durable gate exactly like approvals: row persists before the
/// interrupt, REST answer is authoritative, resume validated against
/// it, agent answered with {action, content?} per schema 1.26.1.
#[allow(clippy::too_many_arguments)]
async fn handle_elicitation_request(
    st: &AppState,
    emitter: &RunEmitter,
    handle: &Arc<AcpHandle>,
    session_record_id: &str,
    conversation_id: &str,
    thread_id: &str,
    msg: &Value,
    message_id: &str,
    upd_state: &mut UpdateState,
) -> bool {
    let run_id = emitter.run_id.clone();
    let params = &msg["params"];
    let message = params["message"]
        .as_str()
        .unwrap_or("The agent has a question.")
        .to_string();
    let mode = params["mode"].as_str().unwrap_or("form").to_string();
    let schema = params["requestedSchema"].clone();
    let elicitation_id = new_id();
    let _ = execute(&st.pool,
        "INSERT INTO elicitations (id,conversation_id,session_id,run_id,message,mode,schema_json,status,created_at) VALUES (?,?,?,?,?,?,?,'pending',?)",
        &[json!(elicitation_id), json!(conversation_id), json!(session_record_id),
          json!(run_id), json!(message), json!(mode),
          json!(schema.to_string()), json!(now_rfc3339())]).await;
    st.acp.lock().await.parked_elicitations.insert(
        elicitation_id.clone(),
        ParkedPermission {
            handle: handle.clone(),
            request_id: msg["id"].clone(),
            run_id: run_id.clone(),
            session_record_id: session_record_id.to_string(),
            conversation_id: conversation_id.to_string(),
            message_id: message_id.to_string(),
        },
    );
    move_token(st, &run_id, "waiting_approval", "waiting").await;
    let _ = execute(
        &st.pool,
        "UPDATE runs SET status='waiting_approval' WHERE id=?",
        &[json!(run_id)],
    )
    .await;
    for event in upd_state.finish(message_id) {
        emitter.emit(event).await;
    }
    upd_state.push_data_part(
        "raxor.elicitation.requested",
        json!({"elicitationId": elicitation_id, "message": message}),
    );
    emitter
        .emit(json!({"type":"CUSTOM","name":"raxor.elicitation.requested",
        "value":{"elicitationId": elicitation_id, "message": message}}))
        .await;
    emitter
        .emit(
            json!({"type":"RUN_FINISHED","threadId":thread_id,"runId":run_id,
        "outcome":{"type":"interrupt","interrupts":[
            {"id":elicitation_id,"reason":"elicitation","message":message,
             "metadata":{"elicitationId":elicitation_id,"mode":mode,
                         "requestedSchema":schema,
                         "url":params["url"]}}]}}),
        )
        .await;
    true
}

#[allow(clippy::too_many_arguments)]
async fn drive_prompt(
    st: AppState,
    emitter: RunEmitter,
    handle: Arc<AcpHandle>,
    session_record_id: String,
    conversation_id: String,
    thread_id: String,
    prompt_blocks: Vec<Value>,
    frontend_tools: Vec<Value>,
    branch: BranchContext,
) {
    let run_id = emitter.run_id.clone();
    let acp_session = handle
        .acp_session_id
        .lock()
        .await
        .clone()
        .unwrap_or_default();
    let mut events_rx = handle.events.subscribe();
    let (done_tx, mut done_rx) = oneshot::channel::<anyhow::Result<Value>>();
    {
        let h = handle.clone();
        tokio::spawn(async move {
            let r = h
                .request(
                    "session/prompt",
                    json!({
                        "sessionId": acp_session,
                        "prompt": prompt_blocks
                    }),
                )
                .await;
            let _ = done_tx.send(r);
        });
    }
    let message_id = new_id();
    let mut upd_state = UpdateState {
        frontend_tools: frontend_tool_names(&frontend_tools),
        ..Default::default()
    };
    // C1: labelled branch note (fork + session mode) as a persisted
    // data part, live and after reload.
    if let Some(note) = &branch.note {
        upd_state.push_data_part("raxor.branch", note.clone());
        emitter
            .emit(json!({"type":"CUSTOM","name":"raxor.branch","value":note}))
            .await;
    }
    let mut prompt_done: Option<anyhow::Result<Value>> = None;
    let mut parked = false;
    loop {
        tokio::select! {
            ev = events_rx.recv() => {
                let Ok(msg) = ev else { break };
                let method = msg["method"].as_str().unwrap_or("");
                if method == "session/update" {
                    let upd = &msg["params"]["update"];
                    if upd["sessionUpdate"] == "session_info_update" {
                        if let Some(title) = upd["title"].as_str().filter(|t| !t.is_empty()) {
                            // ThreadList title without polling (LI mapping):
                            // persist so /conversations reflects it too —
                            // unless the user renamed it (A3).
                            apply_agent_title(&st.pool, &conversation_id, title).await;
                        }
                    }
                    record_usage_event(&st.pool, &run_id, &conversation_id,
                        &session_record_id, upd).await;
                    emit_update(&emitter, upd, &message_id, &mut upd_state).await;
                    maybe_capture_artifact(&st, &emitter, &conversation_id, upd, &mut upd_state).await;
                    emit_activity(&emitter, &handle).await;
                } else if (method == "session/request_permission"
                    && handle_permission_request(&st, &emitter, &handle,
                        &session_record_id, &conversation_id, &thread_id,
                        &msg, &message_id, &mut upd_state).await)
                    || (method == "elicitation/create"
                        && handle_elicitation_request(&st, &emitter, &handle,
                            &session_record_id, &conversation_id, &thread_id,
                            &msg, &message_id, &mut upd_state).await)
                {
                    parked = true;
                    break;
                }
            }
            done = &mut done_rx => {
                prompt_done = Some(done.unwrap_or_else(|_| Err(anyhow::anyhow!("prompt task lost"))));
                while let Ok(msg) = events_rx.try_recv() {
                    if msg["method"] == "session/update" {
                        record_usage_event(&st.pool, &run_id, &conversation_id,
                            &session_record_id, &msg["params"]["update"]).await;
                        emit_update(&emitter, &msg["params"]["update"], &message_id, &mut upd_state).await;
                        maybe_capture_artifact(&st, &emitter, &conversation_id, &msg["params"]["update"], &mut upd_state).await;
                    }
                }
                break;
            }
        }
    }
    // Terminal cue (LI 2026-12-30): a run must never end
    // silently — connection lost, non-end_turn stop, or no
    // final text all get a persisted notice with Continue.
    if !parked {
        let notice = match &prompt_done {
            None => Some("Run interrupted: the agent connection                 ended before the task finished. Progress above is                 kept — send \"continue\" to resume."),
            Some(Ok(result)) => {
                let stop = result["stopReason"].as_str()
                    .unwrap_or("end_turn");
                if stop == "cancelled" {
                    Some("Run cancelled. Progress above is kept —                         send \"continue\" to resume.")
                } else if stop != "end_turn" {
                    Some("Run stopped before finishing                         (stop reason reported by agent). Progress                         above is kept — send \"continue\" to resume.")
                } else if upd_state.text_acc.trim().is_empty() {
                    Some("Run finished without a final answer.                         Progress above is kept — send \"continue\"                         to resume.")
                } else { None }
            }
            Some(Err(_)) => None, // RUN_ERROR below is the cue
        };
        if let Some(text) = notice {
            upd_state.push_data_part("raxor.notice", json!({"text": text, "kind": "interrupted"}));
            emitter
                .emit(json!({"type":"CUSTOM",
                "name":"raxor.notice",
                "value":{"text": text, "kind": "interrupted"}}))
                .await;
        }
    }
    persist_assistant_message(
        &st,
        &conversation_id,
        &run_id,
        &message_id,
        &upd_state.text_acc.clone(),
        &upd_state.parts.clone(),
        &branch,
    )
    .await;
    if parked {
        // Keep the prompt-completion channel for the resume run: the
        // agent is still inside the same session/prompt, blocked on
        // the permission response.
        st.acp
            .lock()
            .await
            .prompt_done
            .insert(session_record_id.clone(), done_rx);
        return;
    }
    for event in upd_state.finish(&message_id) {
        emitter.emit(event).await;
    }
    match prompt_done {
        Some(Ok(result)) => {
            let stop = result["stopReason"].as_str().unwrap_or("end_turn");
            let status = if stop == "cancelled" {
                "cancelled"
            } else {
                "completed"
            };
            move_token(
                &st,
                &run_id,
                if status == "cancelled" {
                    "cancelled"
                } else {
                    "done"
                },
                status,
            )
            .await;
            let _ = execute(
                &st.pool,
                "UPDATE runs SET status=?, completed_at=? WHERE id=?",
                &[json!(status), json!(now_rfc3339()), json!(run_id)],
            )
            .await;
            let outcome = json!({"type":"success"});
            emitter
                .emit(
                    json!({"type":"RUN_FINISHED","threadId":thread_id,"runId":run_id,
                "outcome":outcome}),
                )
                .await;
        }
        Some(Err(e)) => {
            move_token(&st, &run_id, "failed", "failed").await;
            let _ = execute(
                &st.pool,
                "UPDATE runs SET status='failed', completed_at=? WHERE id=?",
                &[json!(now_rfc3339()), json!(run_id)],
            )
            .await;
            let mut message = humanize_acp_error(&e.to_string());
            if let Some(notice) =
                crate::rsi::quota_notice_for_run(&st, &run_id, &e.to_string()).await
            {
                message = format!("{message}\n{notice}");
            }
            emitter
                .emit(json!({"type":"RUN_ERROR","message":message,"code":"acp_error"}))
                .await;
        }
        None => {
            move_token(&st, &run_id, "failed", "failed").await;
            let _ = execute(
                &st.pool,
                "UPDATE runs SET status='failed', completed_at=? WHERE id=?",
                &[json!(now_rfc3339()), json!(run_id)],
            )
            .await;
            emitter
                .emit(json!({"type":"RUN_ERROR",
                "message":"Agent connection ended before the task finished",
                "code":"acp_disconnected"}))
                .await;
        }
    }
}

/// Wave A5 attachment ACP leg: the last user message as (id, display
/// text, ACP prompt content blocks, assistant-ui parts to persist).
/// AG-UI media parts ({type:image|audio|video|document,
/// source:{type:data|url,value,mimeType}, metadata:{filename}}) map
/// to ACP blocks (image/audio/resource/resource_link), gated on the
/// agent's declared promptCapabilities — unsupported media degrades
/// to a text reference instead of an invalid prompt the agent would
/// reject. Legacy {type:image,image:dataUrl} / {type:file,data}
/// shapes are tolerated for direct API callers.
pub struct PromptInput {
    pub id: Option<String>,
    pub text: String,
    pub blocks: Vec<Value>,
    pub parts: Vec<Value>,
}

fn strip_data_url(v: &str) -> (Option<String>, &str) {
    if let Some(rest) = v.strip_prefix("data:") {
        if let Some((meta, data)) = rest.split_once(',') {
            let mime = meta.split(';').next().filter(|m| !m.is_empty());
            return (mime.map(|m| m.to_string()), data);
        }
    }
    (None, v)
}

pub fn extract_prompt(input: &Value, capabilities: &Value) -> Option<PromptInput> {
    let caps = &capabilities["promptCapabilities"];
    let cap = |k: &str| caps[k] == true;
    let messages = input["messages"].as_array()?;
    for m in messages.iter().rev() {
        if m["role"] != "user" {
            continue;
        }
        let id = m["id"].as_str().map(|s| s.to_string());
        if let Some(s) = m["content"].as_str() {
            if s.is_empty() {
                continue;
            }
            return Some(PromptInput {
                id,
                text: s.to_string(),
                blocks: vec![json!({"type": "text", "text": s})],
                parts: vec![json!({"type": "text", "text": s})],
            });
        }
        let Some(parts) = m["content"].as_array() else {
            continue;
        };
        let mut text_parts: Vec<String> = Vec::new();
        let mut blocks: Vec<Value> = Vec::new();
        let mut ui_parts: Vec<Value> = Vec::new();
        for part in parts {
            match part["type"].as_str().unwrap_or("") {
                "text" => {
                    if let Some(t) = part["text"].as_str().filter(|t| !t.is_empty()) {
                        text_parts.push(t.to_string());
                        blocks.push(json!({"type": "text", "text": t}));
                        ui_parts.push(json!({"type": "text", "text": t}));
                    }
                }
                kind @ ("image" | "audio" | "video" | "document" | "file" | "binary") => {
                    // Normalize the several wire shapes to
                    // (data-or-url, is_url, mime, filename).
                    let filename = part["metadata"]["filename"]
                        .as_str()
                        .or(part["filename"].as_str())
                        .unwrap_or("attachment")
                        .to_string();
                    let (raw, is_url, mime) = if part["source"].is_object() {
                        let src = &part["source"];
                        (
                            src["value"].as_str().unwrap_or("").to_string(),
                            src["type"] == "url",
                            src["mimeType"].as_str().map(|m| m.to_string()),
                        )
                    } else if let Some(img) = part["image"].as_str() {
                        (img.to_string(), false, None)
                    } else if let Some(data) = part["data"].as_str() {
                        (
                            data.to_string(),
                            false,
                            part["mimeType"].as_str().map(|m| m.to_string()),
                        )
                    } else if let Some(url) = part["url"].as_str() {
                        (
                            url.to_string(),
                            true,
                            part["mimeType"].as_str().map(|m| m.to_string()),
                        )
                    } else {
                        continue;
                    };
                    if raw.is_empty() {
                        continue;
                    }
                    let (url_mime, data) = if is_url {
                        (None, raw.as_str())
                    } else {
                        strip_data_url(&raw)
                    };
                    let mime = mime.or(url_mime).unwrap_or_else(|| match kind {
                        "image" => "image/png".into(),
                        "audio" => "audio/mpeg".into(),
                        _ => "application/octet-stream".into(),
                    });
                    let is_image = kind == "image" || mime.starts_with("image/");
                    let is_audio = kind == "audio" || mime.starts_with("audio/");
                    // Persisted UI part: render back as image/file.
                    if is_image {
                        let image = if is_url {
                            raw.clone()
                        } else {
                            format!("data:{mime};base64,{data}")
                        };
                        ui_parts.push(json!({"type": "image", "image": image,
                                             "filename": filename}));
                    } else {
                        let file_data = if is_url {
                            raw.clone()
                        } else {
                            format!("data:{mime};base64,{data}")
                        };
                        ui_parts.push(json!({"type": "file", "data": file_data,
                                             "filename": filename, "mimeType": mime}));
                    }
                    // ACP block, capability-gated.
                    if is_url {
                        blocks.push(json!({"type": "resource_link", "uri": raw,
                                           "name": filename, "mimeType": mime}));
                    } else if is_image && cap("image") {
                        blocks.push(json!({"type": "image", "data": data,
                                           "mimeType": mime}));
                    } else if is_audio && cap("audio") {
                        blocks.push(json!({"type": "audio", "data": data,
                                           "mimeType": mime}));
                    } else if cap("embeddedContext") {
                        blocks.push(json!({"type": "resource", "resource": {
                            "uri": format!("attachment://{filename}"),
                            "mimeType": mime, "blob": data}}));
                    } else {
                        blocks.push(json!({"type": "text", "text": format!(
                            "[attachment: {filename} ({mime}) — agent does not declare {} prompt capability; see artifact lake]",
                            if is_image { "image" } else if is_audio { "audio" } else { "embedded-context" })}));
                    }
                }
                _ => {}
            }
        }
        if blocks.is_empty() {
            continue;
        }
        return Some(PromptInput {
            id,
            text: text_parts.join("\n"),
            blocks,
            parts: ui_parts,
        });
    }
    None
}

/// C2 frontend tools: host-registered client tools declared per run
/// in AG-UI `tools`. Validated + capped here, registered against the
/// ACP session in the frontend-MCP registry, and exposed to the
/// agent as real MCP tools (frontend_mcp.rs). Execution is entirely
/// client-side (mutating tools confirm in the UI first); results
/// return to the agent mid-prompt and are recorded as tool-call
/// parts. No client-originated shared-state writes exist.
pub fn parse_frontend_tools(input: &Value) -> Result<Vec<Value>, String> {
    let Some(raw) = input.get("tools") else {
        return Ok(Vec::new());
    };
    let raw = raw.as_array().ok_or("tools must be an array")?;
    if raw.len() > 32 {
        return Err("at most 32 frontend tools".into());
    }
    let mut seen: Vec<String> = Vec::new();
    let mut tools = Vec::new();
    for tool in raw {
        let name = tool["name"].as_str().unwrap_or("");
        let valid_name = !name.is_empty()
            && name.len() <= 64
            && name.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        if !valid_name {
            return Err(format!("invalid frontend tool name {name:?}"));
        }
        if seen.iter().any(|n| n == name) {
            return Err(format!("duplicate frontend tool {name:?}"));
        }
        seen.push(name.to_string());
        let description = tool["description"].as_str().unwrap_or("");
        if description.chars().count() > 1000 {
            return Err(format!("frontend tool {name} description too long"));
        }
        let parameters = if tool["parameters"].is_null() {
            json!({"type": "object", "properties": {}})
        } else if tool["parameters"].is_object() {
            tool["parameters"].clone()
        } else {
            return Err(format!("frontend tool {name} parameters must be an object"));
        };
        if parameters.to_string().len() > 16 * 1024 {
            return Err(format!("frontend tool {name} parameters oversize"));
        }
        tools.push(json!({"name": name, "description": description,
                          "parameters": parameters}));
    }
    Ok(tools)
}

pub fn frontend_tool_names(tools: &[Value]) -> std::collections::HashSet<String> {
    tools
        .iter()
        .filter_map(|t| t["name"].as_str().map(str::to_string))
        .collect()
}

/// Trailing tool-role messages = frontend tool results returning on
/// a follow-up run: [(toolCallId, content)]. Empty when the last
/// message is anything else (a normal user prompt that merely has
/// tool results earlier in history is not a follow-up).
pub fn extract_frontend_tool_results(input: &Value) -> Vec<(String, String)> {
    let Some(messages) = input["messages"].as_array() else {
        return Vec::new();
    };
    let mut results = Vec::new();
    for m in messages.iter().rev() {
        if m["role"] != "tool" {
            break;
        }
        let Some(tc) = m["toolCallId"].as_str().filter(|t| !t.is_empty()) else {
            break;
        };
        let content = match &m["content"] {
            Value::String(s) => s.clone(),
            Value::Null => String::new(),
            other => other.to_string(),
        };
        results.push((tc.to_string(), content));
    }
    results.reverse();
    results
}

/// Format a completed workflow run's final output as assistant
/// text. The latest-file example gets a readable rendering;
/// anything else is pretty JSON (never a fabricated summary).
pub(crate) fn format_workflow_output(output: &Value) -> String {
    if let (Some(path), Some(first_line)) = (output["path"].as_str(), output["first_line"].as_str())
    {
        let mut text = format!("Latest file: {path}\nFirst line: {first_line}");
        if output["truncated"] == json!(true) {
            text.push_str("\n(first line truncated)");
        }
        return text;
    }
    if let Some(text) = output["text"].as_str().filter(|t| !t.is_empty()) {
        return text.to_string();
    }
    serde_json::to_string_pretty(output).unwrap_or_else(|_| output.to_string())
}

/// Parent for a new user message: the conversation's active head
/// when it is a real message other than this prompt (retry keeps
/// its original parent via ON CONFLICT DO NOTHING), else the
/// newest persisted message. Null parent broke the branch tree on
/// LLM/workflow paths (fallback chaining inverted on reload).
async fn user_prompt_parent(
    st: &AppState,
    conversation_id: &str,
    user_msg_id: &str,
) -> Option<String> {
    let conv = fetch_one(
        &st.pool,
        "SELECT active_head_message_id FROM conversations WHERE id=?",
        &[json!(conversation_id)],
    )
    .await
    .ok()
    .flatten();
    if let Some(head) = conv
        .as_ref()
        .and_then(|c| c["active_head_message_id"].as_str())
        .filter(|h| *h != user_msg_id)
    {
        let exists = fetch_one(
            &st.pool,
            "SELECT id FROM messages WHERE id=? AND conversation_id=?",
            &[json!(head), json!(conversation_id)],
        )
        .await
        .ok()
        .flatten();
        if exists.is_some() {
            return Some(head.to_string());
        }
    }
    fetch_one(
        &st.pool,
        "SELECT id FROM messages WHERE conversation_id=? AND id<>? \
         ORDER BY sequence DESC LIMIT 1",
        &[json!(conversation_id), json!(user_msg_id)],
    )
    .await
    .ok()
    .flatten()
    .and_then(|r| r["id"].as_str().map(str::to_string))
}

/// Persist the user prompt message for a workflow/slash chat run
/// (same shape as an ACP run's user message). Returns its id.
async fn persist_user_prompt(
    st: &AppState,
    conversation_id: &str,
    run_id: &str,
    prompt: &PromptInput,
    now: &str,
) -> Result<String, ApiError> {
    let user_msg_id = prompt.id.clone().unwrap_or_else(new_id);
    if !prompt.text.is_empty() || !prompt.parts.is_empty() {
        let parent = user_prompt_parent(st, conversation_id, &user_msg_id).await;
        execute(&st.pool,
            "INSERT INTO messages (id,conversation_id,run_id,role,content_json,parts_json,sequence,parent_message_id,branch_id,created_at) \
             VALUES (?,?,?,'user',?,?,(SELECT COALESCE(MAX(sequence),0)+1 FROM messages WHERE conversation_id=?),?,'main',?) \
             ON CONFLICT(id) DO NOTHING",
            &[json!(user_msg_id), json!(conversation_id), json!(run_id),
              json!(json!({"text": prompt.text}).to_string()),
              json!(Value::Array(prompt.parts.clone()).to_string()),
              json!(conversation_id),
              parent.map(|v| json!(v)).unwrap_or(Value::Null),
              json!(now)]).await?;
    }
    Ok(user_msg_id)
}

/// AG-UI leg for `executor_kind='workflow'` profiles: launch the
/// profile's workflow (prompt text maps to `params.prompt` when
/// declared, else stored on the run's created event;
/// `forwardedProps.workflowParams` supplies template params), then
/// stream it via `stream_workflow_run_ag_ui`. Launch-time
/// validation errors (missing params, unbound template) return
/// as HTTP errors before any stream starts.
#[allow(clippy::too_many_arguments)]
async fn run_workflow_profile_ag_ui(
    st: AppState,
    owner_id: String,
    thread_id: String,
    run_id: String,
    conversation_id: String,
    conv: Value,
    profile: Value,
    input: Value,
    forwarded: Value,
) -> ApiResult {
    let prompt = extract_prompt(&input, &json!({})).unwrap_or(PromptInput {
        id: None,
        text: String::new(),
        blocks: vec![],
        parts: vec![],
    });
    let params = forwarded
        .get("workflowParams")
        .or_else(|| forwarded.get("params"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let (_status, run) = crate::workflows::launch_profile_workflow(
        st.clone(),
        owner_id,
        &profile,
        &conversation_id,
        conv["primary_workspace_id"].as_str().map(str::to_string),
        conv["primary_worktree_id"].as_str().map(str::to_string),
        params,
        Some(prompt.text.clone()),
        format!("ag-ui:{run_id}"),
    )
    .await?;
    stream_workflow_run_ag_ui(
        st,
        thread_id,
        run_id,
        conversation_id,
        profile,
        prompt,
        run,
        None,
    )
    .await
}

/// Shared AG-UI streaming leg for a launched workflow run (workflow
/// profiles and `/r` slash invocations): persist user/assistant
/// messages like an ACP run, wait bounded (120s) for completion,
/// and stream RUN_STARTED / STATE_SNAPSHOT / CUSTOM
/// raxor.workflow.run / tool-call step parts / TEXT_MESSAGE_* /
/// RUN_FINISHED (RUN_ERROR on workflow failure), so steps+output
/// appear in chat exactly the same however the run was launched.
#[allow(clippy::too_many_arguments)]
async fn stream_workflow_run_ag_ui(
    st: AppState,
    thread_id: String,
    run_id: String,
    conversation_id: String,
    profile: Value,
    prompt: PromptInput,
    run: Value,
    template_name: Option<String>,
) -> ApiResult {
    let workflow_run_id = run["workflow_run_id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let now = now_rfc3339();
    // Provider-run row so history/reattach treat this like any
    // other chat run; no ACP session (acp_session_id NULL).
    execute(&st.pool,
        "INSERT INTO runs (id,conversation_id,acp_session_id,profile_id,profile_revision,workspace_id,worktree_id,status,branch_id,workflow_run_id,created_at,started_at) VALUES (?,?,NULL,?,?,?,?,?,'main',?,?,?) \
         ON CONFLICT(id) DO NOTHING",
        &[json!(run_id), json!(conversation_id),
          profile["id"].clone(), profile["revision"].clone(),
          run["workspace_id"].clone(), run["worktree_id"].clone(),
          json!("running"), json!(workflow_run_id), json!(now), json!(now)]).await?;
    // Petri projection like an ACP run, so the Workflow dialog
    // populates and emitted events carry the workflow id.
    let workflow_id = stamp_run_projection(&st, &run_id, "running", "active").await?;
    let user_msg_id = persist_user_prompt(&st, &conversation_id, &run_id, &prompt, &now).await?;
    let (tx, rx) = mpsc::channel::<Event>(256);
    let emitter = RunEmitter {
        st: st.clone(),
        run_id: run_id.clone(),
        workflow_id: Some(workflow_id),
        tx,
        sequence: Arc::new(AtomicI64::new(0)),
    };
    let snapshot = json!({
        "conversationId": conversation_id,
        "workspaceId": run["workspace_id"],
        "worktreeId": run["worktree_id"],
        "workflowRunId": workflow_run_id,
        "profileId": profile["id"],
        "templateId": run["template_id"],
        "templateName": template_name.clone(),
        "executorKind": "workflow",
        "plan": [], "artifacts": [], "acp": {},
    });
    tokio::spawn(async move {
        emitter
            .emit(json!({"type":"RUN_STARTED","threadId":thread_id,"runId":run_id}))
            .await;
        emitter
            .emit(json!({"type":"STATE_SNAPSHOT","snapshot":snapshot}))
            .await;
        emitter
            .emit(json!({"type":"CUSTOM","name":"raxor.workflow.run","value":{
                "workflowRunId": workflow_run_id,
                "profileId": profile["id"],
                "templateId": run["template_id"],
                "templateName": template_name,
                "templateRevision": run["template_revision"],
            }}))
            .await;
        // Bounded wait/poll for the deterministic run to settle.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(120);
        let (status, failure) = loop {
            let row = fetch_one(
                &st.pool,
                "SELECT status, failure_json FROM workflow_runs WHERE id=?",
                &[json!(workflow_run_id)],
            )
            .await
            .ok()
            .flatten();
            let status = row
                .as_ref()
                .and_then(|r| r["status"].as_str().map(str::to_string))
                .unwrap_or_else(|| "unknown".to_string());
            if matches!(
                status.as_str(),
                "completed" | "failed" | "cancelled" | "waiting_gate" | "needs_reconciliation"
            ) || tokio::time::Instant::now() > deadline
            {
                break (
                    status,
                    row.map(|r| r["failure_json"].clone())
                        .unwrap_or(Value::Null),
                );
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        };
        let (text, run_status, error): (String, &str, Option<String>) = match status.as_str() {
            "completed" => {
                let output = fetch_one(
                    &st.pool,
                    "SELECT output_json FROM transition_executions \
                     WHERE workflow_run_id=? AND status='completed' \
                     ORDER BY completed_at DESC, created_at DESC LIMIT 1",
                    &[json!(workflow_run_id)],
                )
                .await
                .ok()
                .flatten()
                .map(|r| r["output_json"].clone())
                .unwrap_or_else(|| json!({}));
                (format_workflow_output(&output), "completed", None)
            }
            "failed" | "cancelled" => {
                let message = failure["message"]
                    .as_str()
                    .unwrap_or("workflow run did not complete")
                    .to_string();
                (
                    format!("Workflow {status}: {message}"),
                    if status == "failed" {
                        "failed"
                    } else {
                        "cancelled"
                    },
                    Some(message),
                )
            }
            other => (
                format!(
                    "Workflow run {workflow_run_id} is {other}; \
                     it continues in the background — open the workflow \
                     run to follow it."
                ),
                "running",
                None,
            ),
        };
        let message_id = format!("{run_id}-assistant");
        let branch = BranchContext {
            branch_id: MAIN_BRANCH.to_string(),
            parent_message_id: Some(user_msg_id),
            ..Default::default()
        };
        // Chat presentation: transition executions as tool-call
        // timeline parts + prominent final text (same mapping the
        // dialog-launched projection persists).
        let (parts, parts_text) = crate::workflows::workflow_chat_parts(&st, &workflow_run_id)
            .await
            .unwrap_or_else(|| (vec![json!({"type":"text","text":text})], text.clone()));
        let text = if parts_text.is_empty() {
            text
        } else {
            parts_text
        };
        persist_assistant_message(
            &st,
            &conversation_id,
            &run_id,
            &message_id,
            &text,
            &parts,
            &branch,
        )
        .await;
        if run_status != "running" {
            let _ = execute(
                &st.pool,
                "UPDATE runs SET status=?, completed_at=? WHERE id=?",
                &[json!(run_status), json!(now_rfc3339()), json!(run_id)],
            )
            .await;
            // Settle the Petri token with the run (still-running
            // background runs keep the token at `running`).
            let (place, state) = match run_status {
                "completed" => ("done", "completed"),
                "cancelled" => ("cancelled", "cancelled"),
                _ => ("failed", "failed"),
            };
            move_token(&st, &run_id, place, state).await;
        }
        for part in parts.iter().filter(|p| p["type"] == "tool-call") {
            let tc = part["toolCallId"].as_str().unwrap_or_default();
            emitter
                .emit(json!({"type":"TOOL_CALL_START","toolCallId":tc,
                "toolCallName":part["args"]["title"],
                "parentMessageId":message_id}))
                .await;
            emitter
                .emit(json!({"type":"TOOL_CALL_ARGS","toolCallId":tc,
                "delta":part["args"].to_string()}))
                .await;
            emitter
                .emit(json!({"type":"TOOL_CALL_END","toolCallId":tc}))
                .await;
            if !part["result"].is_null() {
                let content = match &part["result"] {
                    Value::String(v) => v.clone(),
                    v => v.to_string(),
                };
                let mut ev = json!({"type":"TOOL_CALL_RESULT",
                    "messageId":new_id(),"toolCallId":tc,
                    "content":content,"role":"tool"});
                if part["isError"] == json!(true) {
                    ev["error"] = json!(content);
                }
                emitter.emit(ev).await;
            }
        }
        emitter
            .emit(json!({"type":"TEXT_MESSAGE_START","messageId":message_id,"role":"assistant"}))
            .await;
        emitter
            .emit(json!({"type":"TEXT_MESSAGE_CONTENT","messageId":message_id,"delta":text}))
            .await;
        emitter
            .emit(json!({"type":"TEXT_MESSAGE_END","messageId":message_id}))
            .await;
        match error {
            Some(message) => {
                emitter
                    .emit(json!({"type":"RUN_ERROR","message":message,"code":"workflow_failed"}))
                    .await;
            }
            None => {
                emitter
                    .emit(
                        json!({"type":"RUN_FINISHED","threadId":thread_id,"runId":run_id,
                        "outcome":{"type":"success"}}),
                    )
                    .await;
            }
        }
    });
    Ok(sse_response(rx))
}

/// Human-readable form of a workflow launch error. The shared
/// launch path reports validation failures as typed JSON
/// (`validation failed: [{code,message,path},...]`), which is
/// opaque in chat; surface the messages instead.
fn humanize_launch_error(e: &ApiError) -> String {
    if let Some(details) = e.1.strip_prefix("validation failed: ") {
        if let Ok(items) = serde_json::from_str::<Vec<Value>>(details) {
            let messages: Vec<String> = items
                .iter()
                .filter_map(|i| i["message"].as_str().map(str::to_string))
                .collect();
            if !messages.is_empty() {
                return messages.join("\n");
            }
        }
    }
    e.1.clone()
}

/// Stream a `/r` error as assistant text + RUN_ERROR and persist
/// user/assistant messages, so the failure is visible in chat
/// (and after reload) instead of an opaque HTTP error. Nothing
/// is launched.
#[allow(clippy::too_many_arguments)]
async fn slash_error_ag_ui(
    st: AppState,
    thread_id: String,
    run_id: String,
    conversation_id: String,
    conv: Value,
    profile: Value,
    prompt: PromptInput,
    message: String,
) -> ApiResult {
    let now = now_rfc3339();
    execute(&st.pool,
        "INSERT INTO runs (id,conversation_id,acp_session_id,profile_id,profile_revision,workspace_id,worktree_id,status,branch_id,created_at,started_at,completed_at) VALUES (?,?,NULL,?,?,?,?,?,'main',?,?,?) \
         ON CONFLICT(id) DO NOTHING",
        &[json!(run_id), json!(conversation_id),
          profile["id"].clone(), profile["revision"].clone(),
          conv["primary_workspace_id"].clone(),
          conv["primary_worktree_id"].clone(),
          json!("failed"), json!(now), json!(now), json!(now)]).await?;
    // Petri projection (token already at `failed`: nothing ran),
    // so the Workflow dialog shows this run instead of "no
    // workflow yet" and its events carry the workflow id.
    let workflow_id = stamp_run_projection(&st, &run_id, "failed", "failed").await?;
    let user_msg_id = persist_user_prompt(&st, &conversation_id, &run_id, &prompt, &now).await?;
    let message_id = format!("{run_id}-assistant");
    let branch = BranchContext {
        branch_id: MAIN_BRANCH.to_string(),
        parent_message_id: Some(user_msg_id),
        ..Default::default()
    };
    persist_assistant_message(
        &st,
        &conversation_id,
        &run_id,
        &message_id,
        &message,
        &[json!({"type":"text","text":message})],
        &branch,
    )
    .await;
    let (tx, rx) = mpsc::channel::<Event>(256);
    let emitter = RunEmitter {
        st: st.clone(),
        run_id: run_id.clone(),
        workflow_id: Some(workflow_id),
        tx,
        sequence: Arc::new(AtomicI64::new(0)),
    };
    tokio::spawn(async move {
        emitter
            .emit(json!({"type":"RUN_STARTED","threadId":thread_id,"runId":run_id}))
            .await;
        emitter
            .emit(json!({"type":"STATE_SNAPSHOT","snapshot":{
                "conversationId": conversation_id,
                "profileId": profile["id"],
                "executorKind": "workflow",
                "plan": [], "artifacts": [], "acp": {},
            }}))
            .await;
        emitter
            .emit(json!({"type":"TEXT_MESSAGE_START","messageId":message_id,"role":"assistant"}))
            .await;
        emitter
            .emit(json!({"type":"TEXT_MESSAGE_CONTENT","messageId":message_id,"delta":message}))
            .await;
        emitter
            .emit(json!({"type":"TEXT_MESSAGE_END","messageId":message_id}))
            .await;
        emitter
            .emit(json!({"type":"RUN_ERROR","message":message,"code":"slash_workflow_error"}))
            .await;
    });
    Ok(sse_response(rx))
}

/// Default lake workspace (`$RAXOR_LAKE_DIR/workspace`): created
/// and registered once, then bound to the conversation. Returns
/// the workspace id. Idempotent across restarts (lookup by root).
pub async fn ensure_default_lake_workspace(
    st: &AppState,
    conversation_id: &str,
) -> anyhow::Result<String> {
    let root = st.cfg.lake_dir.join("workspace");
    std::fs::create_dir_all(&root)?;
    let root = crate::config::Config::absolutize(&root);
    let root_s = root.to_string_lossy().to_string();
    let existing = fetch_one(
        &st.pool,
        "SELECT id FROM workspaces WHERE host_id = 'local' AND root_path = ?",
        &[json!(root_s)],
    )
    .await?;
    let ws_id = match existing {
        Some(row) => row["id"].as_str().unwrap_or_default().to_string(),
        None => {
            let id = new_id();
            let now = now_rfc3339();
            execute(
                &st.pool,
                "INSERT INTO workspaces (id, owner_id, host_id, name, root_path, \
                 vcs_kind, status, created_at, updated_at) \
                 VALUES (?, 'local', 'local', 'Lake workspace', ?, 'none', \
                 'active', ?, ?)",
                &[json!(id), json!(root_s), json!(now.clone()), json!(now)],
            )
            .await?;
            id
        }
    };
    execute(
        &st.pool,
        "UPDATE conversations SET primary_workspace_id = ?, updated_at = ? \
         WHERE id = ? AND (primary_workspace_id IS NULL OR primary_workspace_id = '')",
        &[json!(ws_id), json!(now_rfc3339()), json!(conversation_id)],
    )
    .await?;
    Ok(ws_id)
}

/// `/r[workflow](params) free text` (RSI R1): resolve the template
/// by exact name (owner preferred over system, not archived;
/// ambiguity only among same-tier duplicates), take its latest
/// published revision, coerce params against the declared schema,
/// and launch through the shared `create_run_inner` path, streaming
/// steps+output exactly like a workflow-profile run. Every
/// resolution/validation failure is a human-readable chat error;
/// nothing launches on error. Works from any profile type: the
/// current profile is recorded as launch provenance only.
#[allow(clippy::too_many_arguments)]
async fn run_slash_workflow_ag_ui(
    st: AppState,
    owner_id: Option<String>,
    thread_id: String,
    run_id: String,
    conversation_id: String,
    mut conv: Value,
    profile: Value,
    prompt: PromptInput,
    inv: crate::slash_workflow::SlashInvocation,
) -> ApiResult {
    macro_rules! fail {
        ($msg:expr) => {
            return slash_error_ag_ui(
                st,
                thread_id,
                run_id,
                conversation_id,
                conv,
                profile,
                prompt,
                $msg,
            )
            .await
        };
    }
    if !st.cfg.workflows_enabled {
        fail!("Workflows are disabled on this server, so `/r` cannot run \
               a workflow. (RAXOR_WORKFLOWS is off.)"
            .to_string());
    }
    let Some(owner_id) = owner_id.filter(|k| !k.is_empty()) else {
        fail!("Running a workflow with `/r` needs an authenticated \
               identity; connect with an API key first."
            .to_string());
    };
    // Hyphen/underscore alias: advertised names like
    // `nip-video-maker` resolve to DSL templates named
    // `nip_video_maker` (and vice versa).
    let alias_a = inv.name.replace('-', "_");
    let alias_b = inv.name.replace('_', "-");
    let matches = fetch_all(
        &st.pool,
        "SELECT t.*, \
         (SELECT MAX(COALESCE(r.published_at, r.created_at)) \
          FROM workflow_template_revisions r \
          WHERE r.workflow_template_id = t.id AND r.status = 'published') \
          AS latest_published_at, \
         (SELECT MAX(r.revision) FROM workflow_template_revisions r \
          WHERE r.workflow_template_id = t.id AND r.status = 'published') \
          AS latest_published_revision \
         FROM workflow_templates t \
         WHERE t.name IN (?, ?, ?) \
         AND (t.owner_id = ? OR t.owner_id = 'system') \
         AND t.archived_at IS NULL ORDER BY t.owner_id, t.id",
        &[
            json!(inv.name),
            json!(alias_a),
            json!(alias_b),
            json!(owner_id),
        ],
    )
    .await?;
    // Owner-preferred resolution: publishing your own copy of a
    // system template (same name) shadows the system one.
    // Same-tier duplicates (legacy republishes that created
    // duplicate templates) resolve to the template with the
    // latest published revision instead of failing ambiguous —
    // sole execution must not stall on duplicate names. DSL
    // publish now revisions in place, so duplicates only shrink.
    let (own, system): (Vec<Value>, Vec<Value>) = matches
        .into_iter()
        .partition(|t| t["owner_id"].as_str() == Some(owner_id.as_str()));
    let shadows_system = !own.is_empty() && !system.is_empty();
    let mut tier = if own.is_empty() { system } else { own };
    tier.sort_by(|a, b| {
        b["latest_published_at"]
            .as_str()
            .cmp(&a["latest_published_at"].as_str())
            .then_with(|| {
                b["latest_published_revision"]
                    .as_i64()
                    .cmp(&a["latest_published_revision"].as_i64())
            })
            .then_with(|| b["updated_at"].as_str().cmp(&a["updated_at"].as_str()))
            .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
    });
    if tier.len() > 1 {
        tracing::warn!(
            workflow = %inv.name,
            duplicates = tier.len(),
            chosen = tier[0]["id"].as_str().unwrap_or(""),
            "slash workflow name has duplicate templates;              resolving to latest published revision"
        );
    }
    let template = match tier.len() {
        1.. => tier.into_iter().next().unwrap(),
        0 => {
            let archived = fetch_all(
                &st.pool,
                "SELECT name FROM workflow_templates \
                 WHERE name = ? AND (owner_id = ? OR owner_id = 'system') \
                 AND archived_at IS NOT NULL LIMIT 1",
                &[json!(inv.name), json!(owner_id)],
            )
            .await
            .unwrap_or_default();
            if !archived.is_empty() {
                fail!(format!(
                    "Workflow \"{}\" is archived and cannot be run. \
                     Unarchive it or pick another workflow from the \
                     `/` menu.",
                    inv.name
                ));
            }
            let available = fetch_all(
                &st.pool,
                "SELECT name FROM workflow_templates \
                 WHERE (owner_id = ? OR owner_id = 'system') \
                 AND archived_at IS NULL ORDER BY name LIMIT 51",
                &[json!(owner_id)],
            )
            .await
            .unwrap_or_default();
            let mut names: Vec<String> = Vec::new();
            for r in &available {
                if let Some(name) = r["name"].as_str() {
                    // Owner + system copies share a name; list once.
                    if !names.iter().any(|n| n == name) {
                        names.push(name.to_string());
                    }
                }
            }
            let more = names.len() > 50;
            names.truncate(50);
            fail!(if names.is_empty() {
                format!(
                    "Unknown workflow \"{}\": no workflow templates \
                     exist yet. Create and publish one first, then \
                     run it with /r[name](params) free text.",
                    inv.name
                )
            } else {
                format!(
                    "Unknown workflow \"{}\". Available workflows: {}{}. \
                     Names must match exactly; the `/` menu lists them.",
                    inv.name,
                    names.join(", "),
                    if more { ", …" } else { "" }
                )
            });
        }
    };
    let template_id = template["id"].as_str().unwrap_or_default().to_string();
    let revision = fetch_one(
        &st.pool,
        "SELECT * FROM workflow_template_revisions \
         WHERE workflow_template_id = ? AND status = 'published' \
         ORDER BY revision DESC LIMIT 1",
        &[json!(template_id)],
    )
    .await?;
    let Some(revision) = revision else {
        fail!(format!(
            "Workflow \"{}\" has no published revision yet, so there \
             is nothing to run. Publish a revision first.{}",
            inv.name,
            if shadows_system {
                " (Your copy shadows the system template of the same \
                 name; archive or rename your copy to run the system one.)"
            } else {
                ""
            }
        ));
    };
    let def: raxor_workflow::template::TemplateDefinition =
        match serde_json::from_value(revision["definition_json"].clone()) {
            Ok(def) => def,
            Err(e) => {
                fail!(format!(
                    "Workflow \"{}\" revision {} has an unreadable \
                     definition ({e}); it cannot be launched.",
                    inv.name,
                    revision["revision"].as_i64().unwrap_or(0)
                ));
            }
        };
    // Explicit > prompt-inferred > declared defaults, with
    // provenance (param_sources) when the template declares it;
    // the composer shows the same resolved preview before send.
    let params = match crate::slash_workflow::resolve_params(&def.params, &inv) {
        Ok(resolved) => Value::Object(resolved.params),
        Err(errors) => {
            fail!(format!(
                "Could not run workflow \"{}\":\n{}",
                inv.name,
                errors
                    .iter()
                    .map(|e| format!("- {e}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            ));
        }
    };
    // Free text is always recorded as run prompt provenance; when
    // the template declares a string `prompt` param and it was not
    // set explicitly, coerce_params already bound it there too.
    // Sole execution: a slash run with no bound workspace binds
    // the default lake workspace (created on first use) so
    // workspace handlers/artifacts have a real root instead of
    // failing or scattering into the lake root. The conversation
    // row itself is created by the AG-UI entry when absent.
    if conv["primary_workspace_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .is_none()
    {
        match ensure_default_lake_workspace(&st, &conversation_id).await {
            Ok(ws_id) => conv["primary_workspace_id"] = json!(ws_id),
            Err(e) => fail!(format!(
                "Could not bind the default lake workspace for workflow \"{}\": {e}",
                inv.name
            )),
        }
    }
    let mut body = json!({
        "conversation_id": conversation_id,
        "template_id": template_id,
        "params": params,
        "profile_id": profile["id"],
        "profile_revision": profile["revision"],
    });
    if let Some(ws) = conv["primary_workspace_id"]
        .as_str()
        .filter(|s| !s.is_empty())
    {
        body["workspace_id"] = json!(ws);
    }
    if let Some(wt) = conv["primary_worktree_id"]
        .as_str()
        .filter(|s| !s.is_empty())
    {
        body["worktree_id"] = json!(wt);
    }
    if !inv.free_text.is_empty() {
        body["prompt"] = json!(inv.free_text);
    }
    let run = match crate::workflows::create_run_inner(
        st.clone(),
        owner_id,
        format!("ag-ui:{run_id}"),
        body,
    )
    .await
    {
        Ok((_status, run)) => run,
        Err(e) => {
            fail!(format!(
                "Could not run workflow \"{}\": {}",
                inv.name,
                humanize_launch_error(&e)
            ));
        }
    };
    // Admission preflight can answer 409 with an error body instead
    // of a run; surface its reasons rather than streaming a phantom.
    if let Some(error) = run["error"].as_str() {
        let reasons = run["admission"]["reasons"]
            .as_array()
            .map(|rs| {
                rs.iter()
                    .filter_map(|r| r.as_str())
                    .collect::<Vec<_>>()
                    .join("; ")
            })
            .filter(|s| !s.is_empty());
        fail!(format!(
            "Could not run workflow \"{}\": {error}{}",
            inv.name,
            reasons.map(|r| format!(" ({r})")).unwrap_or_default()
        ));
    }
    stream_workflow_run_ag_ui(
        st,
        thread_id,
        run_id,
        conversation_id,
        profile,
        prompt,
        run,
        Some(inv.name.clone()),
    )
    .await
}

/// Rewrite the last user message's text in an AG-UI payload (the
/// `//r` escape: the agent receives the literal `/r...` text, and
/// the persisted user message shows what the agent saw).
fn rewrite_last_user_text(input: &mut Value, literal: &str) {
    let Some(messages) = input["messages"].as_array_mut() else {
        return;
    };
    for m in messages.iter_mut().rev() {
        if m["role"] != "user" {
            continue;
        }
        if m["content"].is_string() {
            m["content"] = json!(literal);
            return;
        }
        if let Some(parts) = m["content"].as_array_mut() {
            for part in parts.iter_mut() {
                if part["type"] == "text" {
                    part["text"] = json!(literal);
                    return;
                }
            }
        }
        return;
    }
}

/// AG-UI leg for `executor_kind='llm'` profiles (direct LLM
/// executor, docs/LLM-PROVIDERS.md): run the Wave A tool loop
/// (`llm_tools::run_loop`) against the profile's standalone
/// OpenAI-compatible server, mirroring the workflow leg's
/// persistence (provider run row with `acp_session_id` NULL,
/// user/assistant messages, AG-UI RUN_STARTED / STATE_SNAPSHOT /
/// TEXT_MESSAGE_* / TOOL_CALL_* / RUN_FINISHED, RUN_ERROR on
/// failure). No ACP session is created or seeded. History is
/// bounded: profile instructions as the system message, then the
/// last 40 persisted user/assistant text messages of the
/// conversation (the new prompt last, deduplicated by id), each
/// truncated to 8000 chars; prior tool calls enter history only
/// as a labelled one-line summary per message (the model re-reads
/// files with tools when it needs them). Builtin tools are
/// offered only when a workspace/worktree is bound; MCP tools
/// come from the profile config. Mutating/shell/MCP calls pass
/// the durable approval gate: the stream stays open while the
/// approval card decides via REST, then the loop continues in
/// the same run. Provider-reported usage is recorded per turn;
/// absent usage stays unknown. Cancellation (`POST
/// /runs/{id}/cancel` -> `cancel_requested`) sets the loop cancel
/// flag; the profile execution deadline (default 1800s) is
/// execution time, approval waits
/// excluded.
#[allow(clippy::too_many_arguments)]
async fn run_llm_profile_ag_ui(
    st: AppState,
    owner_id: Option<String>,
    thread_id: String,
    run_id: String,
    conversation_id: String,
    conv: Value,
    profile: Value,
    input: Value,
    parallel: bool,
) -> ApiResult {
    let cfg = crate::llm::LlmConfig::from_profile(&profile)
        .map_err(|e| err(StatusCode::BAD_GATEWAY, e))?;
    // Fail fast on a missing secret env var before persisting a run.
    crate::llm::resolve_secret_ref(cfg.api_key_secret_ref.as_deref())
        .map_err(|e| err(StatusCode::BAD_GATEWAY, e))?;
    let tools_cfg = crate::llm_tools::tools_config_from_profile(&profile)
        .map_err(|e| err(StatusCode::BAD_GATEWAY, e))?;
    let prompt = extract_prompt(&input, &json!({})).unwrap_or(PromptInput {
        id: None,
        text: String::new(),
        blocks: vec![],
        parts: vec![],
    });
    if prompt.text.trim().is_empty() {
        return Err(bad("a user message is required for an llm profile run"));
    }
    let user_msg_id = prompt.id.clone().unwrap_or_else(new_id);
    // Bounded history from persisted messages (not the AG-UI
    // payload, which the client could pad): oldest..newest, the
    // current prompt appended once.
    let rows = fetch_all(
        &st.pool,
        "SELECT id, role, content_json, parts_json FROM messages \
         WHERE conversation_id=? AND role IN ('user','assistant') \
         ORDER BY sequence DESC LIMIT 40",
        &[json!(conversation_id.clone())],
    )
    .await
    .unwrap_or_default();
    let mut messages: Vec<Value> = Vec::new();
    if let Some(instructions) = profile["instructions"]
        .as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        messages.push(json!({"role": "system", "content": instructions}));
    }
    for row in rows.iter().rev() {
        if row["id"].as_str() == Some(user_msg_id.as_str()) {
            continue;
        }
        let text = row["content_json"]["text"].as_str().unwrap_or("");
        // Labelled tool summary so the model knows what it already
        // did in this conversation without replaying raw results.
        let tool_summary = row["parts_json"]
            .as_array()
            .map(|parts| {
                parts
                    .iter()
                    .filter(|p| p["type"] == "tool-call")
                    .map(|p| {
                        format!(
                            "{}({}) -> {}",
                            p["toolName"].as_str().unwrap_or("tool"),
                            p["args"]["input"]
                                .to_string()
                                .chars()
                                .take(120)
                                .collect::<String>(),
                            if p["isError"] == json!(true) {
                                "error"
                            } else {
                                "ok"
                            }
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if text.trim().is_empty() && tool_summary.is_empty() {
            continue;
        }
        let mut content: String = text.chars().take(8000).collect();
        if !tool_summary.is_empty() {
            content.push_str(&format!(
                "\n[raxor: tools used in that turn: {}]",
                tool_summary.join("; ")
            ));
        }
        messages.push(json!({
            "role": row["role"],
            "content": content,
        }));
    }
    // RSI coordinator observer (v2): runs for EVERY profile,
    // including manual selection (notice + ledger only; manual
    // override still wins routing). A stalled history injects
    // the evidence ledger so the model starts decontaminated
    // from its refuted hypothesis instead of repeating it.
    {
        let analysis = crate::rsi::analyze_conversation(&st, &conversation_id).await;
        if analysis.is_stalled() {
            crate::rsi::distill_lesson(&st, &conversation_id, &analysis).await;
            messages.push(json!({"role": "system", "content":
                format!("[raxor RSI coordinator] Prior work in                     this conversation is stalled. {} Do not repeat                     clustered actions or the refuted hypothesis.                     State a new hypothesis and a discriminating                     test first.", analysis.ledger)}));
        }
    }
    // RSI knowledge consumption: git definitions, DB utility,
    // deterministic holdout. Matching trigger in prompt or
    // recent history injects lesson + discriminating test.
    {
        let hay = format!(
            "{} {}",
            prompt.text,
            messages
                .iter()
                .filter_map(|m| m["content"].as_str())
                .collect::<Vec<_>>()
                .join(" ")
        );
        for entry in crate::rsi::knowledge_entries() {
            if raxor_workflow::rsi::matching(std::slice::from_ref(&entry), &hay).is_empty() {
                continue;
            }
            let scope = profile["id"].as_str().unwrap_or("");
            if crate::rsi::knowledge_gate(&st, &entry.id, &conversation_id, scope).await {
                messages.push(json!({"role": "system", "content":
                    format!("[raxor RSI knowledge: {}] {}                         Discriminating test: {}",
                        entry.id, entry.statement, entry.test)}));
            }
        }
    }
    messages.push(json!({"role": "user", "content": prompt.text}));

    let now = now_rfc3339();
    execute(&st.pool,
        "INSERT INTO runs (id,conversation_id,acp_session_id,profile_id,profile_revision,workspace_id,worktree_id,status,branch_id,created_at,started_at) VALUES (?,?,NULL,?,?,?,?,?,'main',?,?) \
         ON CONFLICT(id) DO NOTHING",
        &[json!(run_id), json!(conversation_id),
          profile["id"].clone(), profile["revision"].clone(),
          conv["primary_workspace_id"].clone(), conv["primary_worktree_id"].clone(),
          json!("running"), json!(now), json!(now)]).await?;
    let parent = user_prompt_parent(&st, &conversation_id, &user_msg_id).await;
    execute(&st.pool,
        "INSERT INTO messages (id,conversation_id,run_id,role,content_json,parts_json,sequence,parent_message_id,branch_id,created_at) \
         VALUES (?,?,?,'user',?,?,(SELECT COALESCE(MAX(sequence),0)+1 FROM messages WHERE conversation_id=?),?,'main',?) \
         ON CONFLICT(id) DO NOTHING",
        &[json!(user_msg_id), json!(conversation_id), json!(run_id),
          json!(json!({"text": prompt.text}).to_string()),
          json!(Value::Array(prompt.parts.clone()).to_string()),
          json!(conversation_id),
          parent.map(|v| json!(v)).unwrap_or(Value::Null),
          json!(now)]).await?;
    // Petri projection like an ACP run, so the Workflow dialog
    // populates and emitted events carry the workflow id.
    let workflow_id = stamp_run_projection(&st, &run_id, "running", "active").await?;

    let workspace_id = conv["primary_workspace_id"].as_str().map(str::to_string);
    let worktree_id = conv["primary_worktree_id"].as_str().map(str::to_string);
    let (tx, rx) = mpsc::channel::<Event>(256);
    let emitter = RunEmitter {
        st: st.clone(),
        run_id: run_id.clone(),
        workflow_id: Some(workflow_id),
        tx,
        sequence: Arc::new(AtomicI64::new(0)),
    };
    // Steer: register the inbox BEFORE tool preparation (MCP
    // spawn) and snapshot — the UI shows the run as running from
    // RUN_STARTED, so steer must be accepted from that moment,
    // including continue/resume runs (each is a fresh run here).
    // Parallel runs must not steal the main run's steer inbox.
    let steer_inbox = if parallel {
        crate::llm_tools::new_steer_inbox()
    } else {
        crate::llm_tools::register_steer(&st, &conversation_id, &run_id)
    };
    tokio::spawn(async move {
        emitter
            .emit(json!({"type":"RUN_STARTED","threadId":thread_id.clone(),"runId":run_id}))
            .await;
        let message_id = format!("{run_id}-assistant");
        // Prepare the toolset (spawns MCP servers) before the
        // snapshot so the UI state lists the real offered tools.
        let root =
            crate::llm_tools::bound_root(&st, workspace_id.as_deref(), worktree_id.as_deref())
                .await;
        let prepared = match crate::llm_tools::prepare_tools(&tools_cfg, root, &st.cfg.sandbox)
            .await
        {
            Ok(prepared) => prepared,
            Err(message) => {
                emitter
                    .emit(json!({"type":"STATE_SNAPSHOT","snapshot":{
                        "conversationId": conversation_id,
                        "executorKind": "llm", "model": cfg.model,
                        "plan": [], "artifacts": [], "acp": {},
                    }}))
                    .await;
                emitter
                    .emit(json!({"type":"TEXT_MESSAGE_START","messageId":message_id,"role":"assistant"}))
                    .await;
                crate::llm_tools::unregister_steer(&st, &conversation_id, &run_id);
                let unapplied = crate::llm_tools::steer_drain(&steer_inbox);
                let parts: Vec<Value> = if unapplied.is_empty() {
                    Vec::new()
                } else {
                    vec![json!({"type":"data","name":"raxor.steer","data":{
                        "applied": false,
                        "text": unapplied.iter().map(|m| m.text.clone())
                            .collect::<Vec<_>>().join("\n"),
                        "detail": "Steering message was not applied \
                                   (tool preparation failed) — queue \
                                   it as a new message.",
                    }})]
                };
                finish_llm_run(
                    &st,
                    &emitter,
                    &conversation_id,
                    &run_id,
                    &thread_id,
                    &message_id,
                    &message_id,
                    &user_msg_id,
                    "",
                    &parts,
                    Some((message, "llm_config".into())),
                )
                .await;
                return;
            }
        };
        let snapshot = json!({
            "conversationId": conversation_id,
            "workspaceId": conv["primary_workspace_id"],
            "worktreeId": conv["primary_worktree_id"],
            "profileId": profile["id"],
            "executorKind": "llm",
            "model": cfg.model,
            "llm": {
                "preset": cfg.preset,
                "baseUrl": cfg.base_url,
                "model": cfg.model,
                "tools": {
                    "enabled": tools_cfg.enabled,
                    "offered": prepared.tool_names(),
                    "notes": prepared.notes,
                    "workspaceRoot": prepared.root.as_ref()
                        .map(|r| r.to_string_lossy().to_string()),
                },
            },
            "plan": [], "artifacts": [], "acp": {},
        });
        emitter
            .emit(json!({"type":"STATE_SNAPSHOT","snapshot":snapshot}))
            .await;
        // No initial TEXT_MESSAGE_START: it creates an empty
        // text part at position 0, so the final answer renders
        // ABOVE the Thought/tool segment live while reload
        // renders it below (parity, LI 2026-12-30). The first
        // answer flush opens the text segment in place.
        let rules = crate::llm_tools::load_approval_rules(&st, &profile).await;
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (event_tx, mut event_rx) = mpsc::channel::<crate::llm_tools::LoopEvent>(256);
        let loop_ctx = crate::llm_tools::LoopContext {
            st: st.clone(),
            cfg: cfg.clone(),
            tools_cfg: tools_cfg.clone(),
            prepared,
            gate: crate::llm_tools::GateContext {
                owner_id: owner_id.clone(),
                conversation_id: conversation_id.clone(),
                run_id: run_id.clone(),
                workspace_id: workspace_id.clone(),
                worktree_id: worktree_id.clone(),
                rules,
                workflow: None,
            },
            deadline: tokio::time::Instant::now().into_std()
                + std::time::Duration::from_secs(
                    // Serverless bounded slice: function duration
                    // caps each invocation; continuation resumes
                    // from persisted history/events (docs/SERVERLESS.md).
                    if st.cfg.serverless {
                        tools_cfg.execution_deadline_secs.min(
                            std::env::var("RAXOR_RUN_SLICE_SECS")
                                .ok()
                                .and_then(|v| v.parse().ok())
                                .unwrap_or(240),
                        )
                    } else {
                        tools_cfg.execution_deadline_secs
                    },
                ),
            deadline_label: format!(
                "execution deadline ({}s, execution_deadline_secs)",
                tools_cfg.execution_deadline_secs
            ),
            cancel: cancel.clone(),
            steer: Some(steer_inbox.clone()),
        };
        let mut loop_handle =
            tokio::spawn(crate::llm_tools::run_loop(loop_ctx, messages, event_tx));
        let mut upd_state = UpdateState::default();
        let mut text = String::new();
        // Text rounds separated by tool calls are distinct
        // AG-UI segments (base id, then `<id>:t2`, …) so live
        // narration interleaves with tools exactly as the
        // persisted parts render after reload, instead of
        // merging into one paragraph above the tool group.
        let mut text_open = false;
        let mut current_text_id = message_id.clone();
        // Real direct-LLM shape (Qwen4 verified 2026-12-30):
        // provider reasoning_content was dropped, and short
        // narration text rounds ("Now let me check…") between
        // tool calls rendered as one accumulated paragraph
        // above the tool group live, interleaved-but-ungrouped
        // after reload. Fix: reasoning deltas become folded
        // Thought segments, and short text is HELD per round —
        // flushed as a reasoning segment when a tool call
        // follows (narration), as answer text when the run
        // ends or it grows past the narration threshold
        // (substantive answer, streams from then on).
        let mut held_text = String::new();
        let mut text_streaming = false;
        let mut reasoning_segment = 0usize;
        let mut reasoning_open = false;
        let mut current_reasoning_id = String::new();
        macro_rules! emit_reasoning {
            ($delta:expr) => {{
                if !reasoning_open {
                    reasoning_segment += 1;
                    current_reasoning_id = if reasoning_segment <= 1 {
                        format!("{message_id}:r1")
                    } else {
                        format!("{message_id}:r{reasoning_segment}")
                    };
                    reasoning_open = true;
                    emitter.emit(json!({"type":"REASONING_START",
                        "messageId":current_reasoning_id})).await;
                    emitter.emit(json!({"type":"REASONING_MESSAGE_START",
                        "messageId":current_reasoning_id,
                        "role":"reasoning"})).await;
                }
                let delta = upd_state.push_text_part("reasoning", &$delta);
                emitter.emit(json!({"type":"REASONING_MESSAGE_CONTENT",
                    "messageId":current_reasoning_id,"delta":delta})).await;
            }};
        }
        macro_rules! close_reasoning {
            () => {{
                if reasoning_open {
                    #[allow(unused_assignments)]
                    { reasoning_open = false; }
                    emitter.emit(json!({"type":"REASONING_MESSAGE_END",
                        "messageId":current_reasoning_id})).await;
                    emitter.emit(json!({"type":"REASONING_END",
                        "messageId":current_reasoning_id})).await;
                }
            }};
        }
        macro_rules! flush_held_as_text {
            () => {{
                if !held_text.is_empty() {
                    close_reasoning!();
                    if !text_open {
                        // Reuse the base id: a fresh `:t2` id
                        // makes the AG-UI runtime open a SECOND
                        // assistant message live (final answer
                        // split from its Thought segment), while
                        // reload renders one message. Narration
                        // no longer needs text segments — it
                        // folds as reasoning above.
                        current_text_id = message_id.clone();
                        text_open = true;
                        emitter.emit(json!({
                            "type":"TEXT_MESSAGE_START",
                            "messageId":current_text_id,
                            "role":"assistant",
                        })).await;
                    }
                    let held = std::mem::take(&mut held_text);
                    let delta = upd_state.push_text_part("text", &held);
                    text.push_str(&delta);
                    emitter.emit(json!({
                        "type":"TEXT_MESSAGE_CONTENT",
                        "messageId":current_text_id,"delta":delta,
                    })).await;
                }
            }};
        }
        // Backstop: profile execution deadline + one approval wait +
        // slack. The loop itself enforces the real bounds.
        let hard_deadline = tokio::time::Instant::now()
            + std::time::Duration::from_secs(
                tools_cfg.execution_deadline_secs + tools_cfg.approval_timeout_secs + 120,
            );
        let outcome = loop {
            tokio::select! {
                event = event_rx.recv() => {
                    match event {
                        Some(crate::llm_tools::LoopEvent::Reasoning(delta)) => {
                            emit_reasoning!(delta);
                        }
                        Some(crate::llm_tools::LoopEvent::Delta(delta)) => {
                            if text_streaming {
                                let delta =
                                    upd_state.push_text_part("text", &delta);
                                text.push_str(&delta);
                                emitter.emit(json!({
                                    "type":"TEXT_MESSAGE_CONTENT",
                                    "messageId":current_text_id,"delta":delta,
                                })).await;
                            } else {
                                held_text.push_str(&delta);
                                if held_text.len() > 1500 {
                                    text_streaming = true;
                                    flush_held_as_text!();
                                }
                            }
                        }
                        Some(crate::llm_tools::LoopEvent::ToolStarted { call_id, name, args, effect }) => {
                            // Held short text before a tool call
                            // is narration: fold it into the
                            // Thought segment, never a paragraph
                            // above the tool group.
                            if !held_text.trim().is_empty() {
                                let held = std::mem::take(&mut held_text);
                                let held = if upd_state.parts.last()
                                    .is_some_and(|p| p["type"] == "reasoning")
                                {
                                    format!("\n\n{}", held.trim_start())
                                } else {
                                    held
                                };
                                emit_reasoning!(held);
                            } else {
                                held_text.clear();
                            }
                            text_streaming = false;
                            close_reasoning!();
                            if text_open {
                                text_open = false;
                                emitter.emit(json!({
                                    "type":"TEXT_MESSAGE_END",
                                    "messageId":current_text_id,
                                })).await;
                            }
                            let kind = match effect {
                                crate::llm_tools::EffectClass::ReadOnly => "read",
                                crate::llm_tools::EffectClass::Mutating => "edit",
                                crate::llm_tools::EffectClass::Shell => "execute",
                            };
                            let part_args = json!({"title": name, "kind": kind,
                                "status": "in_progress", "input": args});
                            upd_state.upsert_tool_part(&call_id, &name, &part_args);
                            emitter.emit(json!({"type":"TOOL_CALL_START","toolCallId":call_id,
                                "toolCallName":name,"parentMessageId":message_id})).await;
                            emitter.emit(json!({"type":"TOOL_CALL_ARGS","toolCallId":call_id,
                                "delta":part_args.to_string()})).await;
                            emitter.emit(json!({"type":"TOOL_CALL_END","toolCallId":call_id})).await;
                        }
                        Some(crate::llm_tools::LoopEvent::ToolFinished { call_id, name, content, is_error, .. }) => {
                            upd_state.set_tool_result(&call_id, &content, is_error);
                            let mut ev = json!({"type":"TOOL_CALL_RESULT",
                                "messageId":new_id(),"toolCallId":call_id,
                                "content":content,"role":"tool"});
                            if is_error {
                                ev["error"] = json!(content);
                            }
                            emitter.emit(ev).await;
                            // publish_artifact success note becomes
                            // the inline media card (data part +
                            // CUSTOM, persisted like ACP diff cards).
                            if name == "publish_artifact" && !is_error {
                                if let Some(note) = content
                                    .strip_prefix("[raxor artifact] ")
                                    .and_then(|j| serde_json::from_str::<Value>(j).ok())
                                {
                                    upd_state.push_data_part(
                                        "raxor.artifact", note.clone());
                                    emitter.emit(json!({"type":"CUSTOM",
                                        "name":"raxor.artifact",
                                        "value":note})).await;
                                }
                            }
                        }
                        Some(crate::llm_tools::LoopEvent::ApprovalRequested {
                            approval_id, capability, tool_name, title, target_path, args,
                        }) => {
                            let note = json!({"approvalId":approval_id,
                                "capability":capability,"toolTitle":title,
                                "targetPath":target_path,"toolName":tool_name,
                                "rawInput":args,"llmTool":true});
                            upd_state.push_data_part("raxor.approval.requested", note.clone());
                            emitter.emit(json!({"type":"CUSTOM",
                                "name":"raxor.approval.requested","value":note})).await;
                        }
                        Some(crate::llm_tools::LoopEvent::ApprovalDecided {
                            approval_id, decision, tool_name,
                        }) => {
                            let note = json!({"approvalId":approval_id,
                                "decision":decision,"toolName":tool_name});
                            upd_state.push_data_part("raxor.approval.decided", note.clone());
                            emitter.emit(json!({"type":"CUSTOM",
                                "name":"raxor.approval.decided","value":note})).await;
                        }
                        Some(crate::llm_tools::LoopEvent::ApprovalAutoGranted {
                            capability, tool_name, target_path,
                        }) => {
                            let note = json!({"capability":capability,
                                "toolTitle":tool_name,"targetPath":target_path});
                            upd_state.push_data_part("raxor.approval.auto_granted", note.clone());
                            emitter.emit(json!({"type":"CUSTOM",
                                "name":"raxor.approval.auto_granted","value":note})).await;
                        }
                        Some(crate::llm_tools::LoopEvent::Compaction {
                            detail, summary, method, before_chars, after_chars,
                            messages_compacted,
                        }) => {
                            let note = json!({"detail":detail, "summary":summary,
                                "method":method, "beforeChars":before_chars,
                                "afterChars":after_chars,
                                "messagesCompacted":messages_compacted});
                            upd_state.push_data_part("raxor.compaction", note.clone());
                            emitter.emit(json!({"type":"CUSTOM",
                                "name":"raxor.compaction","value":note})).await;
                        }
                        Some(crate::llm_tools::LoopEvent::RsiNotice { detail }) => {
                            let note = json!({"text": detail,
                                "kind": "rsi_stall"});
                            upd_state.push_data_part(
                                "raxor.notice", note.clone());
                            emitter.emit(json!({"type":"CUSTOM",
                                "name":"raxor.notice","value":note})).await;
                        }
                        Some(crate::llm_tools::LoopEvent::Retry { detail, .. }) => {
                            let note = json!({"detail":detail});
                            upd_state.push_data_part("raxor.retry", note.clone());
                            emitter.emit(json!({"type":"CUSTOM",
                                "name":"raxor.retry","value":note})).await;
                        }
                        Some(crate::llm_tools::LoopEvent::Status {
                            turn, phase, detail, elapsed_secs,
                            estimated_input_tokens,
                        }) => {
                            // Transient prefill heartbeat: emitted
                            // live, never persisted as a data part.
                            emitter.emit(json!({"type":"CUSTOM",
                                "name":"raxor.prefill",
                                "value":{"detail":detail,"phase":phase,
                                    "elapsedSecs":elapsed_secs,
                                    "estimatedInputTokens":estimated_input_tokens,
                                    "turn":turn}})).await;
                        }
                        Some(crate::llm_tools::LoopEvent::Context {
                            turn, tokens, source, limit_tokens, trigger_tokens,
                        }) => {
                            // Live context occupancy -> AG-UI state
                            // /context; the composer ring reads it
                            // during the run (never persisted).
                            let value = json!({"tokens":tokens,
                                "limitTokens":limit_tokens,
                                "triggerTokens":trigger_tokens,
                                "source":source,"turn":turn,
                                "conversationId":conversation_id});
                            emitter.emit(state_delta("/context", value)).await;
                        }
                        Some(crate::llm_tools::LoopEvent::SteerApplied {
                            id, text: steer_text, turn,
                        }) => {
                            // Persist as a labelled user message
                            // (history + Petri prompt unit) and a
                            // data part in the assistant stream at
                            // the exact boundary position (chat
                            // label + Petri steer transition,
                            // context version bump).
                            let note = json!({"id": id,
                                "text": steer_text, "turn": turn,
                                "applied": true});
                            let _ = execute(&st.pool,
                                "INSERT INTO messages (id,conversation_id,run_id,role,content_json,parts_json,sequence,parent_message_id,branch_id,created_at) \
                                 VALUES (?,?,?,'user',?,?,(SELECT COALESCE(MAX(sequence),0)+1 FROM messages WHERE conversation_id=?),?,'main',?) \
                                 ON CONFLICT(id) DO NOTHING",
                                &[json!(id), json!(conversation_id),
                                  json!(run_id),
                                  json!(json!({"text": steer_text}).to_string()),
                                  json!(json!([
                                      {"type":"data","name":"raxor.steer",
                                       "data":note},
                                      {"type":"text","text":steer_text},
                                  ]).to_string()),
                                  json!(conversation_id),
                                  json!(user_msg_id),
                                  json!(now_rfc3339())]).await;
                            upd_state.push_data_part("raxor.steer", note.clone());
                            emitter.emit(json!({"type":"CUSTOM",
                                "name":"raxor.steer","value":note})).await;
                        }
                        Some(crate::llm_tools::LoopEvent::TurnUsage { turn, usage, model }) => {
                            crate::llm::record_llm_usage_ordered(
                                &st.pool,
                                owner_id.as_deref(),
                                &cfg,
                                usage,
                                model.as_deref(),
                                crate::llm::LlmUsageLinks {
                                    run_id: Some(run_id.clone()),
                                    conversation_id: Some(conversation_id.clone()),
                                    ..Default::default()
                                },
                                turn as u64,
                            )
                            .await;
                        }
                        None => {
                            // Loop task ended; collect its outcome.
                            match (&mut loop_handle).await {
                                Ok(result) => break result,
                                Err(e) => break Err(crate::llm_tools::LoopError::Provider(
                                    format!("llm tool loop task failed: {e}"))),
                            }
                        }
                    }
                }
                _ = tokio::time::sleep(std::time::Duration::from_millis(200)) => {
                    let status = fetch_one(&st.pool,
                        "SELECT status FROM runs WHERE id=?",
                        &[json!(run_id.clone())]).await.ok().flatten()
                        .and_then(|r| r["status"].as_str().map(str::to_string));
                    if status.as_deref() == Some("cancel_requested") {
                        cancel.store(true, Ordering::SeqCst);
                    }
                    if tokio::time::Instant::now() > hard_deadline {
                        cancel.store(true, Ordering::SeqCst);
                        loop_handle.abort();
                        break Err(crate::llm_tools::LoopError::Timeout(format!(
                            "LLM provider at {} did not finish within the run ceiling",
                            cfg.base_url)));
                    }
                }
            }
        };
        // Run ended: held short text is the answer.
        flush_held_as_text!();
        // Steer cleanup: unregister, and never silently drop a
        // steer that arrived after the last turn boundary.
        crate::llm_tools::unregister_steer(&st, &conversation_id, &run_id);
        let unapplied = crate::llm_tools::steer_drain(&steer_inbox);
        if !unapplied.is_empty() {
            let note = json!({
                "applied": false,
                "text": unapplied.iter().map(|m| m.text.clone())
                    .collect::<Vec<_>>().join("\n"),
                "detail": "Steering message arrived after the run's \
                           last turn boundary and was not applied — \
                           send it as a new message or queue it.",
            });
            upd_state.push_data_part("raxor.steer", note.clone());
            emitter
                .emit(json!({"type":"CUSTOM",
                "name":"raxor.steer","value":note}))
                .await;
        }
        match outcome {
            Ok(_done) => {
                finish_llm_run(
                    &st,
                    &emitter,
                    &conversation_id,
                    &run_id,
                    &thread_id,
                    &message_id,
                    &current_text_id,
                    &user_msg_id,
                    &text,
                    &upd_state.parts,
                    None,
                )
                .await;
            }
            Err(crate::llm_tools::LoopError::Cancelled) => {
                if !text.is_empty() || !upd_state.parts.is_empty() {
                    let branch = BranchContext {
                        branch_id: MAIN_BRANCH.to_string(),
                        parent_message_id: Some(user_msg_id.clone()),
                        ..Default::default()
                    };
                    persist_assistant_message(
                        &st,
                        &conversation_id,
                        &run_id,
                        &message_id,
                        &text,
                        &upd_state.parts,
                        &branch,
                    )
                    .await;
                }
                let _ = execute(
                    &st.pool,
                    "UPDATE runs SET status='cancelled', completed_at=? WHERE id=?",
                    &[json!(now_rfc3339()), json!(run_id)],
                )
                .await;
                if text_open {
                    emitter
                        .emit(json!({"type":"TEXT_MESSAGE_END",
                            "messageId":current_text_id}))
                        .await;
                }
                emitter
                    .emit(json!({"type":"RUN_ERROR","message":"run cancelled",
                                "code":"cancelled"}))
                    .await;
            }
            Err(error) => {
                if error.resumable() {
                    // Persisted Continue affordance: progress is in
                    // history, a fresh run with "continue" resumes.
                    let note = json!({"detail": error.message(),
                               "prompt": "continue"});
                    upd_state.push_data_part("raxor.resume", note.clone());
                    emitter
                        .emit(json!({"type":"CUSTOM","name":"raxor.resume",
                                     "value":note}))
                        .await;
                }
                finish_llm_run(
                    &st,
                    &emitter,
                    &conversation_id,
                    &run_id,
                    &thread_id,
                    &message_id,
                    &current_text_id,
                    &user_msg_id,
                    &text,
                    &upd_state.parts,
                    Some((error.message(), error.error_class().to_string())),
                )
                .await;
            }
        }
    });
    Ok(sse_response(rx))
}

/// Persist the assistant message + settle the run row + close the
/// AG-UI stream for an LLM chat run. Partial text and tool parts
/// are kept on provider error (labelled by the RUN_ERROR that
/// follows them).
#[allow(clippy::too_many_arguments)]
async fn finish_llm_run(
    st: &AppState,
    emitter: &RunEmitter,
    conversation_id: &str,
    run_id: &str,
    thread_id: &str,
    message_id: &str,
    text_message_id: &str,
    user_msg_id: &str,
    text: &str,
    parts: &[Value],
    error: Option<(String, String)>,
) {
    let branch = BranchContext {
        branch_id: MAIN_BRANCH.to_string(),
        parent_message_id: Some(user_msg_id.to_string()),
        ..Default::default()
    };
    if !text.is_empty() || !parts.is_empty() {
        let parts = if parts.is_empty() {
            vec![json!({"type":"text","text":text})]
        } else {
            parts.to_vec()
        };
        persist_assistant_message(
            st,
            conversation_id,
            run_id,
            message_id,
            text,
            &parts,
            &branch,
        )
        .await;
    }
    let _ = execute(
        &st.pool,
        "UPDATE runs SET status=?, completed_at=? WHERE id=?",
        &[
            json!(if error.is_some() {
                "failed"
            } else {
                "completed"
            }),
            json!(now_rfc3339()),
            json!(run_id),
        ],
    )
    .await;
    // Settle the Petri token with the run.
    if error.is_some() {
        move_token(st, run_id, "failed", "failed").await;
    } else {
        move_token(st, run_id, "done", "completed").await;
    }
    emitter
        .emit(json!({"type":"TEXT_MESSAGE_END","messageId":text_message_id}))
        .await;
    match error {
        Some((message, code)) => {
            let mut message = message;
            if let Some(notice) =
                crate::rsi::quota_notice_for_run(st, run_id, &message.clone()).await
            {
                message = format!("{message}\n{notice}");
            }
            emitter
                .emit(json!({"type":"RUN_ERROR","message":message,"code":code}))
                .await;
        }
        None => {
            emitter
                // threadId is required by the AG-UI RUN_FINISHED
                // schema; omitting it renders a client validation
                // error card under every direct-LLM reply.
                .emit(json!({"type":"RUN_FINISHED","threadId":thread_id,
                                "runId":run_id,
                                "outcome":{"type":"success"}}))
                .await;
        }
    }
}

/// Startup reconciliation for chat runs orphaned by a server
/// restart (LI 2026-12-30): the loop task dies with the process
/// but the run row stays `running`, so reload reattach replays
/// then live-tails a producer that no longer exists — last tool
/// call "Running" for 466s+, past its own 90s timeout. Mark
/// such runs failed and append a terminal RUN_ERROR event so
/// replay ends with an explanation and Continue can resume.
/// Workflow chat runs (workflow_run_id set) are excluded: their
/// worker resumes durably. waiting_approval gates are durable
/// and stay parked.
pub async fn reconcile_orphaned_chat_runs(st: &AppState) {
    let rows = fetch_all(
        &st.pool,
        "SELECT id, event_sequence FROM runs \
         WHERE status IN ('running', 'cancel_requested') \
           AND workflow_run_id IS NULL LIMIT 500",
        &[],
    )
    .await
    .unwrap_or_default();
    for row in rows {
        let Some(run_id) = row["id"].as_str().map(str::to_string) else {
            continue;
        };
        let seq = row["event_sequence"].as_i64().unwrap_or(0) + 1;
        let event = json!({
            "type": "RUN_ERROR",
            "message": "run interrupted by a server restart — \
                        Continue to resume from the persisted history",
            "code": "server_restart",
        });
        let _ = execute(
            &st.pool,
            "INSERT INTO workflow_events \
             (event_id,run_id,workflow_id,sequence,kind,payload_json,source,created_at) \
             VALUES (?,?,NULL,?,?,?,?,?)",
            &[
                json!(new_id()),
                json!(run_id.clone()),
                json!(seq),
                json!("RUN_ERROR"),
                json!(event.to_string()),
                json!("reconcile"),
                json!(now_rfc3339()),
            ],
        )
        .await;
        let _ = execute(
            &st.pool,
            "UPDATE runs SET status='failed', completed_at=?, \
             event_sequence=? WHERE id=?",
            &[json!(now_rfc3339()), json!(seq), json!(run_id)],
        )
        .await;
    }
}

pub async fn ag_ui(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(input): Json<Value>,
) -> ApiResult {
    let thread_id = input["threadId"].as_str().unwrap_or("").to_string();
    if thread_id.is_empty() {
        return Err(bad("threadId required"));
    }
    let run_id = input["runId"]
        .as_str()
        .map(|s| s.to_string())
        .unwrap_or_else(new_id);
    let forwarded = input["forwardedProps"].clone();
    let conversation_id = forwarded["conversationId"]
        .as_str()
        .unwrap_or(&thread_id)
        .to_string();

    if let Some(cursor) = forwarded["eventCursor"].as_str() {
        // A1 resumable-stream reattach: same runId + eventCursor
        // replays persisted events after the cursor, then live-tails
        // the run (polling workflow_events, which the emitter writes
        // before sending) until it settles — reload/disconnect
        // mid-run continues exactly once instead of truncating.
        let after = parse_cursor(cursor).unwrap_or(0);
        let existing = fetch_one(
            &st.pool,
            "SELECT * FROM runs WHERE id=?",
            &[json!(run_id.clone())],
        )
        .await?;
        if existing.is_some() {
            let (tx, rx) = mpsc::channel::<Event>(256);
            let pool = st.pool.clone();
            tokio::spawn(async move {
                let mut last = after;
                let mut replay_pending = true;
                // Bounded tail: prompt timeout is 180s; approval
                // parks flip status to waiting_approval (settled for
                // this stream — resume is a new run).
                let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(600);
                loop {
                    let rows = fetch_all(
                        &pool,
                        "SELECT * FROM workflow_events WHERE run_id=? AND sequence>? ORDER BY sequence",
                        &[json!(run_id.clone()), json!(last)],
                    )
                    .await
                    .unwrap_or_default();
                    let had_rows = !rows.is_empty();
                    let batch: Vec<(i64, String, Value)> = rows
                        .iter()
                        .map(|row| {
                            (
                                row["sequence"].as_i64().unwrap_or(0),
                                row["kind"].as_str().unwrap_or("CUSTOM").to_string(),
                                row["payload_json"].clone(),
                            )
                        })
                        .collect();
                    if let Some((seq, _, _)) = batch.last() {
                        last = *seq;
                    }
                    for (seq, kind, payload) in coalesce_replay(batch) {
                        if tx
                            .send(
                                Event::default()
                                    .id(make_cursor(seq))
                                    .event(kind)
                                    .data(payload.to_string()),
                            )
                            .await
                            .is_err()
                        {
                            return; // client went away again
                        }
                    }
                    if replay_pending {
                        replay_pending = false;
                        // Synthetic marker separating replay from
                        // live tail: the client transport buffers
                        // replay and applies it in one batch, so
                        // the composer stays responsive. Never
                        // persisted; older clients render unknown
                        // raxor.* CUSTOM as state-only (nothing).
                        let marker = json!({
                            "type": "CUSTOM",
                            "name": "raxor.replay_caught_up",
                            "value": { "seq": last },
                        });
                        if tx
                            .send(
                                Event::default()
                                    .id(make_cursor(last))
                                    .event("CUSTOM")
                                    .data(marker.to_string()),
                            )
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    let status = fetch_one(
                        &pool,
                        "SELECT status FROM runs WHERE id=?",
                        &[json!(run_id.clone())],
                    )
                    .await
                    .ok()
                    .flatten()
                    .and_then(|r| r["status"].as_str().map(|s| s.to_string()));
                    let settled = matches!(
                        status.as_deref(),
                        Some("completed" | "failed" | "cancelled" | "waiting_approval") | None
                    );
                    if settled && !had_rows {
                        break;
                    }
                    if tokio::time::Instant::now() > deadline {
                        break;
                    }
                    if !had_rows {
                        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                    }
                }
            });
            return Ok(sse_response(rx));
        }
    }

    let conv = fetch_one(
        &st.pool,
        "SELECT * FROM conversations WHERE id=?",
        &[json!(conversation_id.clone())],
    )
    .await?;
    let conv = match conv {
        Some(c) => c,
        None => {
            let now = now_rfc3339();
            execute(&st.pool,
                "INSERT INTO conversations (id,title,primary_workspace_id,status,created_at,updated_at) VALUES (?,?,?,?,?,?)",
                &[json!(conversation_id), json!("New conversation"),
                  forwarded["workspaceId"].clone(), json!("active"), json!(now), json!(now)]).await?;
            fetch_one(
                &st.pool,
                "SELECT * FROM conversations WHERE id=?",
                &[json!(conversation_id.clone())],
            )
            .await?
            .unwrap()
        }
    };
    if conv["status"] == "archived" {
        return Err(err(StatusCode::CONFLICT, "conversation is archived"));
    }
    // forwardedProps.workspaceId binds (or rebinds) the workspace for
    // this and subsequent runs; resolve_session_record supersedes any
    // session created in the old cwd.
    bind_workspace(&st, &conversation_id, forwarded["workspaceId"].as_str())
        .await
        .map_err(|e| bad(e.to_string()))?;
    let conv = fetch_one(
        &st.pool,
        "SELECT * FROM conversations WHERE id=?",
        &[json!(conversation_id.clone())],
    )
    .await?
    .unwrap_or(conv);

    // C2: host-declared frontend tools for this run (validated;
    // malformed declarations are a host bug -> 400, never silently
    // dropped or executed).
    let frontend_tools =
        parse_frontend_tools(&input).map_err(|e| bad(format!("frontend tools: {e}")))?;
    let resume = input["resume"].as_array().cloned().unwrap_or_default();
    if !resume.is_empty() {
        return resume_run(
            st,
            thread_id,
            run_id,
            conversation_id,
            resume,
            frontend_tools,
        )
        .await;
    }

    let profile_id = forwarded["profileId"]
        .as_str()
        .unwrap_or("default")
        .to_string();
    let profile = if profile_id == "auto" {
        let prompt_text = extract_prompt(&input, &json!({}))
            .map(|p| p.text)
            .unwrap_or_default();
        match resolve_auto_profile(&st, &conversation_id, &prompt_text)
            .await
        {
            Some((profile, reason)) => {
                tracing::info!(conversation_id, reason,
                    profile_id = profile["id"].as_str().unwrap_or(""),
                    "auto profile routed");
                profile
            }
            None => fetch_one(
                &st.pool,
                "SELECT * FROM profiles WHERE id='default'                  ORDER BY revision DESC LIMIT 1",
                &[],
            ).await?.ok_or_else(|| not_found("profile"))?,
        }
    } else {
        fetch_one(
            &st.pool,
            "SELECT * FROM profiles WHERE id=? ORDER BY revision DESC LIMIT 1",
            &[json!(profile_id.clone())],
        )
        .await?
        .ok_or_else(|| not_found("profile"))?
    };
    // RSI R1 `/r` slash workflows: intercept before profile
    // dispatch, from any profile type. Resume continuations
    // returned above; frontend tool-result continuations (trailing
    // tool messages) are never intercepted, so an earlier `/r`
    // prompt in history cannot relaunch. `//r...` escapes to the
    // literal `/r...` prompt for the agent/profile below.
    let mut input = input;
    let last_is_tool = input["messages"]
        .as_array()
        .and_then(|ms| ms.last())
        .map(|m| m["role"] == "tool")
        .unwrap_or(false);
    if !last_is_tool && extract_frontend_tool_results(&input).is_empty() {
        if let Some(prompt) = extract_prompt(&input, &json!({})) {
            match crate::slash_workflow::parse_slash(&prompt.text) {
                crate::slash_workflow::SlashOutcome::NotSlash => {}
                crate::slash_workflow::SlashOutcome::Literal(literal) => {
                    rewrite_last_user_text(&mut input, &literal);
                }
                crate::slash_workflow::SlashOutcome::Error(message) => {
                    return slash_error_ag_ui(
                        st,
                        thread_id,
                        run_id,
                        conversation_id,
                        conv,
                        profile,
                        prompt,
                        message,
                    )
                    .await;
                }
                crate::slash_workflow::SlashOutcome::Invocation(inv) => {
                    let owner_id = identity
                        .as_ref()
                        .map(|Extension(id)| id.key_id.clone())
                        .filter(|k| !k.is_empty());
                    return run_slash_workflow_ag_ui(
                        st,
                        owner_id,
                        thread_id,
                        run_id,
                        conversation_id,
                        conv,
                        profile,
                        prompt,
                        inv,
                    )
                    .await;
                }
            }
        }
    }
    // Workflow profiles execute their template instead of an ACP
    // agent: launch the workflow run, wait bounded for completion,
    // and stream the result as assistant text. No ACP session is
    // created. (Branch forks/tool-result continuations are ACP
    // concepts and do not apply; the prompt is a fresh workflow
    // launch in the conversation's bound workspace.)
    if profile["executor_kind"].as_str() == Some("workflow") {
        let owner_id = identity
            .as_ref()
            .map(|Extension(id)| id.key_id.clone())
            .filter(|k| !k.is_empty())
            .ok_or_else(|| err(StatusCode::UNAUTHORIZED, "authenticated identity required"))?;
        return run_workflow_profile_ag_ui(
            st,
            owner_id,
            thread_id,
            run_id,
            conversation_id,
            conv,
            profile,
            input,
            forwarded,
        )
        .await;
    }
    // Direct LLM profiles stream from a standalone
    // OpenAI-compatible server; no ACP session is created.
    if profile["executor_kind"].as_str() == Some("llm") {
        let owner_id = identity
            .as_ref()
            .map(|Extension(id)| id.key_id.clone())
            .filter(|k| !k.is_empty());
        return run_llm_profile_ag_ui(
            st,
            owner_id,
            thread_id,
            run_id,
            conversation_id,
            conv,
            profile,
            input,
            false,
        )
        .await;
    }
    let agent_id = profile["agent_id"].as_str().unwrap_or("fake").to_string();

    // C1 branch determination. Edit forks arrive explicitly via
    // forwardedProps.branchFork {editedFromMessageId, branchId,
    // parentMessageId}; normal sends infer parent/branch from the
    // visible-path message ids in the AG-UI payload (continuing a
    // navigated-to branch), falling back to the conversation's
    // active head for single-message API callers. Regenerate (prompt
    // id already persisted) keeps the prompt's branch; the new
    // assistant is a sibling under the same user message.
    let tool_results = extract_frontend_tool_results(&input);
    let prompt_id_hint = extract_prompt(&input, &json!({})).and_then(|p| p.id);
    let rows = fetch_all(
        &st.pool,
        "SELECT * FROM messages WHERE conversation_id=? ORDER BY sequence",
        &[json!(conversation_id.clone())],
    )
    .await?;
    let row_by_id = |id: &str| rows.iter().find(|r| r["id"].as_str() == Some(id));
    let legacy_parent_of = |row: &Value| -> Option<String> {
        let path = branch_path(&rows, row["id"].as_str().unwrap_or(""));
        if path.len() >= 2 {
            path[path.len() - 2]["id"].as_str().map(str::to_string)
        } else {
            row["parent_message_id"].as_str().map(str::to_string)
        }
    };
    let fork = forwarded["branchFork"].clone();
    let mut branch = BranchContext {
        branch_id: MAIN_BRANCH.to_string(),
        ..Default::default()
    };
    let mut source_branch: Option<String> = None;
    if fork.is_object() {
        let edited_id = fork["editedFromMessageId"]
            .as_str()
            .filter(|v| !v.is_empty())
            .ok_or_else(|| bad("branchFork.editedFromMessageId required"))?
            .to_string();
        let branch_id = fork["branchId"]
            .as_str()
            .filter(|v| valid_branch_id(v) && *v != MAIN_BRANCH)
            .ok_or_else(|| bad("branchFork.branchId invalid"))?
            .to_string();
        let edited = row_by_id(&edited_id)
            .ok_or_else(|| bad("branchFork edited message not in conversation"))?;
        if edited["role"] != "user" {
            return Err(bad("only user messages can be edited into a fork"));
        }
        if prompt_id_hint.as_deref() == Some(edited_id.as_str()) {
            return Err(bad("edited prompt must be a new message id"));
        }
        let parent = legacy_parent_of(edited);
        if let Some(claimed) = fork["parentMessageId"].as_str() {
            if Some(claimed) != parent.as_deref() {
                return Err(bad(
                    "branchFork.parentMessageId disagrees with edited message parent",
                ));
            }
        }
        // A branch id is one fork: reuse for a different edit is a
        // client bug, never silently merge two lineages.
        if rows.iter().any(|r| {
            r["branch_id"].as_str() == Some(branch_id.as_str())
                && r["edited_from_message_id"].as_str() != Some(edited_id.as_str())
                && r["edited_from_message_id"].as_str().is_some()
        }) {
            return Err(bad("branchFork.branchId already used for another edit"));
        }
        source_branch = Some(branch_of(edited));
        branch.branch_id = branch_id;
        branch.prompt_parent_message_id = parent;
        branch.edited_from_message_id = Some(edited_id);
    } else if let Some(existing) = prompt_id_hint
        .as_deref()
        .and_then(row_by_id)
        .filter(|_| tool_results.is_empty())
    {
        // Regenerate/retry of a persisted prompt.
        branch.branch_id = branch_of(existing);
        branch.prompt_parent_message_id = legacy_parent_of(existing);
    } else {
        // Last visible-path message (before the new prompt) that the
        // server knows is the parent; its branch is continued.
        let input_ids: Vec<String> = input["messages"]
            .as_array()
            .map(|ms| {
                ms.iter()
                    .filter_map(|m| m["id"].as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let parent_row = input_ids
            .iter()
            .rev()
            .filter(|id| Some(id.as_str()) != prompt_id_hint.as_deref())
            .find_map(|id| row_by_id(id.as_str()))
            .or_else(|| conv["active_head_message_id"].as_str().and_then(row_by_id))
            .or_else(|| rows.last());
        if let Some(parent) = parent_row {
            branch.branch_id = branch_of(parent);
            branch.prompt_parent_message_id = parent["id"].as_str().map(str::to_string);
        } else if let Some(active) = conv["active_branch_id"].as_str() {
            branch.branch_id = active.to_string();
        }
    }

    let session_record_id = resolve_session_record(
        &st,
        &conversation_id,
        &agent_id,
        &branch.branch_id,
        branch.edited_from_message_id.as_deref(),
        source_branch.as_deref(),
    )
    .await
    .map_err(|e| err(StatusCode::BAD_GATEWAY, humanize_acp_error(&e.to_string())))?;
    // C2: register host tools before session setup/prompt so the
    // frontend MCP server lists them when the agent asks.
    st.frontend_mcp
        .register_tools(&session_record_id, &conversation_id, frontend_tools.clone())
        .await;
    let handle = ensure_session(&st, &session_record_id)
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, humanize_acp_error(&e.to_string())))?;
    let capabilities = handle.capabilities.lock().await.clone();
    // C2 follow-up run: trailing tool-role messages are frontend tool
    // results returning to the agent. They are not a user message —
    // the result is recorded on the original tool-call part
    // (backfilled below) and delivered to the agent as a labelled
    // prompt, since ACP has no mid-prompt tool-result channel.
    let prompt = if tool_results.is_empty() {
        extract_prompt(&input, &capabilities).unwrap_or(PromptInput {
            id: None,
            text: String::new(),
            blocks: vec![json!({"type": "text", "text": ""})],
            parts: vec![],
        })
    } else {
        let text = tool_results
            .iter()
            .map(|(tc, content)| format!("[frontend tool result] toolCallId={tc} result={content}"))
            .collect::<Vec<_>>()
            .join("\n");
        PromptInput {
            id: None,
            blocks: vec![json!({"type": "text", "text": text.clone()})],
            text: String::new(), // not persisted as a user message
            parts: vec![],
        }
    };
    let user_msg_id = prompt.id.clone().unwrap_or_else(new_id);
    branch.parent_message_id = if tool_results.is_empty() {
        Some(user_msg_id.clone())
    } else {
        branch.prompt_parent_message_id.clone()
    };
    let prompt_text = prompt.text.clone();
    let mut prompt_blocks = prompt.blocks.clone();
    let prompt_parts = prompt.parts.clone();

    // C1 session establishment for this branch: resumed/loaded when
    // the agent advertised load/resume and reattach succeeded;
    // otherwise a fresh session whose first prompt carries the
    // labelled branch-history seed (ancestors only).
    let sess_row = fetch_one(
        &st.pool,
        "SELECT * FROM acp_sessions WHERE id=?",
        &[json!(session_record_id.clone())],
    )
    .await?;
    let seed_mode = sess_row
        .as_ref()
        .and_then(|r| r["seed_mode"].as_str().map(str::to_string));
    let mut just_seeded = false;
    // Catch-up seed (LI 2026-12-30): existing session created
    // before seeding existed, or profile switched away and
    // back — if the previous run used a different profile,
    // this agent missed that history; seed it once per switch.
    let catch_up = if tool_results.is_empty() && seed_mode.as_deref() != Some("pending") {
        let prev = fetch_one(
            &st.pool,
            "SELECT profile_id, created_at FROM runs              WHERE conversation_id=? ORDER BY created_at DESC LIMIT 1",
            &[json!(conversation_id.clone())],
        ).await.ok().flatten();
        match prev {
            Some(r) => {
                let prev_profile = r["profile_id"].as_str().unwrap_or("");
                let seeded_at = sess_row
                    .as_ref()
                    .and_then(|s| s["state_json"]["seeded_at"].as_str().map(str::to_string));
                prev_profile != profile["id"].as_str().unwrap_or("")
                    && seeded_at.as_deref() < r["created_at"].as_str()
            }
            None => false,
        }
    } else {
        false
    };
    if (seed_mode.as_deref() == Some("pending") || catch_up) && tool_results.is_empty() {
        let ancestors = branch
            .prompt_parent_message_id
            .as_deref()
            .map(|pid| branch_path(&rows, pid))
            .unwrap_or_default();
        let seed = branch_seed_text(
            &branch.branch_id,
            branch.edited_from_message_id.as_deref(),
            &ancestors,
        );
        prompt_blocks.insert(0, json!({"type": "text", "text": seed}));
        let _ = execute(
            &st.pool,
            "UPDATE acp_sessions SET seed_mode='seeded-history' WHERE id=?",
            &[json!(session_record_id.clone())],
        )
        .await;
        // Record seed time for catch-up detection.
        if let Some(row) = &sess_row {
            let mut state = row["state_json"].clone();
            if !state.is_object() {
                state = json!({});
            }
            state["seeded_at"] = json!(now_rfc3339());
            let _ = execute(
                &st.pool,
                "UPDATE acp_sessions SET state_json=? WHERE id=?",
                &[json!(state.to_string()), json!(session_record_id.clone())],
            )
            .await;
        }
        just_seeded = true;
    }
    let session_mode = if just_seeded {
        Some("seeded-history".to_string())
    } else if branch.edited_from_message_id.is_some()
        && matches!(seed_mode.as_deref(), Some("resumed" | "loaded"))
    {
        seed_mode.clone()
    } else if branch.branch_id != MAIN_BRANCH {
        Some("continued".to_string())
    } else {
        None
    };
    branch.session_mode = session_mode.clone();
    if branch.edited_from_message_id.is_some() || just_seeded {
        let mode = session_mode.as_deref().unwrap_or("continued");
        branch.note = Some(json!({
            "branchId": branch.branch_id,
            "editedFromMessageId": branch.edited_from_message_id,
            "parentMessageId": branch.prompt_parent_message_id,
            "sessionMode": mode,
            "label": branch_session_label(mode),
        }));
    }

    if !tool_results.is_empty() {
        let parts: Vec<Value> = tool_results
            .iter()
            .map(|(tc, content)| {
                let failed = serde_json::from_str::<Value>(content)
                    .map(|v| v.get("error").is_some())
                    .unwrap_or(false);
                let mut part = json!({"type": "tool-call",
                    "toolCallId": tc, "result": content});
                if failed {
                    part["isError"] = json!(true);
                }
                part
            })
            .collect();
        backfill_tool_results(&st, &conversation_id, "", &parts).await;
    }
    let now = now_rfc3339();
    execute(&st.pool,
        "INSERT INTO runs (id,conversation_id,acp_session_id,profile_id,profile_revision,workspace_id,worktree_id,status,parent_message_id,branch_id,edited_from_message_id,branch_session_mode,created_at,started_at) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        &[json!(run_id), json!(conversation_id), json!(session_record_id),
          profile["id"].clone(), profile["revision"].clone(),
          conv["primary_workspace_id"].clone(), conv["primary_worktree_id"].clone(),
          json!("running"),
          branch.prompt_parent_message_id.clone().map(|v| json!(v)).unwrap_or(Value::Null),
          json!(branch.branch_id),
          branch.edited_from_message_id.clone().map(|v| json!(v)).unwrap_or(Value::Null),
          session_mode.clone().map(|v| json!(v)).unwrap_or(Value::Null),
          json!(now), json!(now)]).await?;
    let workflow_id = create_projection(&st, &run_id).await?;
    execute(
        &st.pool,
        "UPDATE runs SET workflow_id=? WHERE id=?",
        &[json!(workflow_id), json!(run_id)],
    )
    .await?;
    move_token(&st, &run_id, "running", "active").await;
    if !prompt_text.is_empty() || !prompt_parts.is_empty() {
        // A5: user parts (text/image/file) persist so attachments
        // render back after reload, not just the prose. C1: parent /
        // branch / edited-from persist with the forked message; the
        // original row is never mutated.
        execute(&st.pool,
            "INSERT INTO messages (id,conversation_id,run_id,role,content_json,parts_json,sequence,parent_message_id,branch_id,edited_from_message_id,created_at) \
             VALUES (?,?,?,'user',?,?,(SELECT COALESCE(MAX(sequence),0)+1 FROM messages WHERE conversation_id=?),?,?,?,?) \
             ON CONFLICT(id) DO NOTHING",
            &[json!(user_msg_id), json!(conversation_id), json!(run_id),
              json!(json!({"text": prompt_text}).to_string()),
              json!(Value::Array(prompt_parts).to_string()),
              json!(conversation_id),
              branch.prompt_parent_message_id.clone().map(|v| json!(v)).unwrap_or(Value::Null),
              json!(branch.branch_id),
              branch.edited_from_message_id.clone().map(|v| json!(v)).unwrap_or(Value::Null),
              json!(now)]).await?;
        let _ = execute(
            &st.pool,
            "UPDATE conversations SET active_branch_id=?, \
             active_head_message_id=?, updated_at=? WHERE id=?",
            &[
                json!(branch.branch_id),
                json!(user_msg_id),
                json!(now_rfc3339()),
                json!(conversation_id),
            ],
        )
        .await;
    }
    st.acp
        .lock()
        .await
        .run_sessions
        .insert(run_id.clone(), session_record_id.clone());
    let (tx, rx) = mpsc::channel::<Event>(256);
    let emitter = RunEmitter {
        st: st.clone(),
        run_id: run_id.clone(),
        workflow_id: Some(workflow_id),
        tx,
        sequence: Arc::new(AtomicI64::new(0)),
    };
    let folded = handle.session_state.lock().await.clone();
    let mut acp_snapshot = folded["acp"].clone();
    if !acp_snapshot.is_object() {
        acp_snapshot = json!({});
    }
    if !acp_snapshot["subagents"].is_object() {
        // Per-id /acp/subagents/<id> deltas need the parent map.
        acp_snapshot["subagents"] = json!({});
    }
    acp_snapshot["branch"] = json!({
        "branchId": branch.branch_id,
        "editedFromMessageId": branch.edited_from_message_id,
        "sessionMode": session_mode,
        "label": session_mode.as_deref().map(branch_session_label),
    });
    let snapshot = json!({
        "conversationId": conversation_id, "workspaceId": conv["primary_workspace_id"],
        "worktreeId": conv["primary_worktree_id"],
        "plan": folded["plan"].clone(), "artifacts": [],
        "acp": acp_snapshot
    });
    tokio::spawn(async move {
        emitter
            .emit(json!({"type":"RUN_STARTED","threadId":thread_id,"runId":run_id}))
            .await;
        emitter
            .emit(json!({"type":"STATE_SNAPSHOT","snapshot":snapshot}))
            .await;
        drive_prompt(
            st,
            emitter,
            handle,
            session_record_id,
            conversation_id,
            thread_id,
            prompt_blocks,
            frontend_tools,
            branch,
        )
        .await;
    });
    Ok(sse_response(rx))
}

async fn resume_run(
    st: AppState,
    thread_id: String,
    run_id: String,
    conversation_id: String,
    resume: Vec<Value>,
    frontend_tools: Vec<Value>,
) -> ApiResult {
    // Each entry is a durable gate: approval (permission) or
    // elicitation (option list / question flow). REST record is
    // authoritative; resume payload must agree with it.
    struct Gate {
        kind: &'static str,
        id: String,
        row: Value,
        response: Value,
        note_name: &'static str,
        note: Value,
    }
    let mut entries: Vec<Gate> = Vec::new();
    for entry in &resume {
        if let Some(elicitation_id) = entry["payload"]["elicitationId"].as_str() {
            let row = fetch_one(
                &st.pool,
                "SELECT * FROM elicitations WHERE id=?",
                &[json!(elicitation_id)],
            )
            .await?
            .ok_or_else(|| not_found("elicitation"))?;
            if row["status"] == "pending" {
                return Err(err(
                    StatusCode::CONFLICT,
                    "elicitation not answered; POST /api/v1/elicitations/{id}/answer first",
                ));
            }
            let action = row["action"].as_str().unwrap_or("cancel").to_string();
            if let Some(claimed) = entry["payload"]["action"].as_str() {
                if claimed != action {
                    return Err(err(
                        StatusCode::CONFLICT,
                        "resume action disagrees with durable elicitation record",
                    ));
                }
            }
            let content = row["answer_json"].clone();
            let response = if action == "accept" {
                json!({"action": "accept", "content": content})
            } else {
                json!({"action": action})
            };
            entries.push(Gate {
                kind: "elicitation",
                id: elicitation_id.to_string(),
                note_name: "raxor.elicitation.answered",
                note: json!({"elicitationId": elicitation_id, "action": action,
                             "message": row["message"], "content": content}),
                row,
                response,
            });
            continue;
        }
        let approval_id = entry["payload"]["approvalId"]
            .as_str()
            .or(entry["interruptId"].as_str())
            .unwrap_or("")
            .to_string();
        let approval = fetch_one(
            &st.pool,
            "SELECT * FROM approvals WHERE id=?",
            &[json!(approval_id.clone())],
        )
        .await?
        .ok_or_else(|| not_found("approval"))?;
        // Wave A LLM tool gate: no interrupt was emitted and no
        // resume run exists — the loop polls the durable row in the
        // original run. A resume here would be a duplicate prompt.
        if approval["target_json"]["llmTool"].as_bool() == Some(true) {
            return Err(err(
                StatusCode::CONFLICT,
                "LLM tool approvals are decided via POST /api/v1/approvals/{id}/decision; the tool loop continues in the original run",
            ));
        }
        if approval["status"] == "pending" {
            return Err(err(
                StatusCode::CONFLICT,
                "approval not decided; POST /api/v1/approvals/{id}/decision first",
            ));
        }
        let decision = approval["scope"].as_str().unwrap_or("deny").to_string();
        if let Some(claimed) = entry["payload"]["decision"].as_str() {
            if claimed != decision {
                return Err(err(
                    StatusCode::CONFLICT,
                    "resume decision disagrees with durable approval record",
                ));
            }
        }
        // Answer with an option the agent actually offered (by kind);
        // an invented optionId is treated by Copilot as a host-policy
        // rejection with no HITL (LI 2026-12-24).
        let options = &approval["target_json"]["options"];
        let outcome = match choose_permission_option(options, &decision) {
            Some(option) => json!({"outcome":"selected","optionId":option}),
            None => json!({"outcome":"cancelled"}),
        };
        entries.push(Gate {
            kind: "approval",
            id: approval_id.clone(),
            note_name: "raxor.approval.decided",
            note: json!({"approvalId":approval_id,"decision":decision,
                   "capability":approval["capability"],
                   "toolCallId":approval["tool_call_id"],
                   "toolTitle":approval["target_json"]["toolCall"]["title"],
                   "toolKind":approval["target_json"]["toolCall"]["kind"]}),
            row: approval,
            response: json!({"outcome": outcome}),
        });
    }
    let parent_run = entries[0].row["run_id"].as_str().unwrap_or("").to_string();
    let session_record_id = entries[0].row["session_id"]
        .as_str()
        .unwrap_or("")
        .to_string();
    // C2: keep the frontend MCP registry current on resume runs too.
    st.frontend_mcp
        .register_tools(&session_record_id, &conversation_id, frontend_tools.clone())
        .await;
    let conv = fetch_one(
        &st.pool,
        "SELECT * FROM conversations WHERE id=?",
        &[json!(conversation_id.clone())],
    )
    .await?;
    // C1: continuation run inherits the parked run's branch triple.
    let parent_run_row = fetch_one(
        &st.pool,
        "SELECT * FROM runs WHERE id=?",
        &[json!(parent_run.clone())],
    )
    .await
    .ok()
    .flatten();
    let branch = BranchContext {
        branch_id: parent_run_row
            .as_ref()
            .map(branch_of)
            .unwrap_or_else(|| MAIN_BRANCH.to_string()),
        prompt_parent_message_id: parent_run_row
            .as_ref()
            .and_then(|r| r["parent_message_id"].as_str().map(str::to_string)),
        parent_message_id: None,
        edited_from_message_id: parent_run_row
            .as_ref()
            .and_then(|r| r["edited_from_message_id"].as_str().map(str::to_string)),
        session_mode: parent_run_row
            .as_ref()
            .and_then(|r| r["branch_session_mode"].as_str().map(str::to_string)),
        note: None,
    };
    let now = now_rfc3339();
    execute(&st.pool,
        "INSERT INTO runs (id,conversation_id,acp_session_id,parent_run_id,workspace_id,worktree_id,status,parent_message_id,branch_id,edited_from_message_id,branch_session_mode,created_at,started_at) VALUES (?,?,?,?,?,?, 'running',?,?,?,?,?,?)",
        &[json!(run_id), json!(conversation_id), json!(session_record_id), json!(parent_run),
          conv.as_ref().map(|c| c["primary_workspace_id"].clone()).unwrap_or(Value::Null),
          conv.as_ref().map(|c| c["primary_worktree_id"].clone()).unwrap_or(Value::Null),
          branch.prompt_parent_message_id.clone().map(|v| json!(v)).unwrap_or(Value::Null),
          json!(branch.branch_id),
          branch.edited_from_message_id.clone().map(|v| json!(v)).unwrap_or(Value::Null),
          branch.session_mode.clone().map(|v| json!(v)).unwrap_or(Value::Null),
          json!(now), json!(now)]).await?;
    let workflow_id = create_projection(&st, &run_id).await?;
    execute(
        &st.pool,
        "UPDATE runs SET workflow_id=? WHERE id=?",
        &[json!(workflow_id), json!(run_id)],
    )
    .await?;
    move_token(&st, &run_id, "running", "active").await;
    let mut parked_list: Vec<(Value, ParkedPermission)> = Vec::new();
    for gate in &entries {
        let parked = {
            let mut reg = st.acp.lock().await;
            if gate.kind == "elicitation" {
                reg.parked_elicitations.remove(&gate.id)
            } else {
                reg.parked.remove(&gate.id)
            }
        };
        if let Some(parked) = parked {
            parked_list.push((gate.response.clone(), parked));
        }
    }
    // The parent run settled when it parked; the continuation is this
    // new run. Mark it completed so reattach/queue never resurrect a
    // decided gate as still-waiting (A1/A6 interaction).
    let _ = execute(
        &st.pool,
        "UPDATE runs SET status='completed', completed_at=? \
         WHERE id=? AND status='waiting_approval'",
        &[json!(now_rfc3339()), json!(parent_run.clone())],
    )
    .await;
    let resume_message_id = parked_list
        .first()
        .map(|(_, parked)| parked.message_id.clone());
    let handle = match parked_list.first() {
        Some((_, parked)) => parked.handle.clone(),
        None => ensure_session(&st, &session_record_id)
            .await
            .map_err(|e| err(StatusCode::BAD_GATEWAY, humanize_acp_error(&e.to_string())))?,
    };
    // Subscribe BEFORE answering so no updates are lost.
    let events_rx = handle.events.subscribe();
    for (response, parked) in &parked_list {
        parked
            .handle
            .respond(&parked.request_id, response.clone())
            .await;
    }
    let (tx, rx) = mpsc::channel::<Event>(256);
    let emitter = RunEmitter {
        st: st.clone(),
        run_id: run_id.clone(),
        workflow_id: Some(workflow_id),
        tx,
        sequence: Arc::new(AtomicI64::new(0)),
    };
    let decision_notes: Vec<(String, Value)> = entries
        .iter()
        .map(|g| (g.note_name.to_string(), g.note.clone()))
        .collect();
    tokio::spawn(async move {
        emitter
            .emit(
                json!({"type":"RUN_STARTED","threadId":thread_id,"runId":run_id,
            "parentRunId": parent_run}),
            )
            .await;
        drive_resume(
            st,
            emitter,
            handle,
            session_record_id,
            events_rx,
            thread_id,
            conversation_id,
            decision_notes,
            resume_message_id,
            frontend_tools,
            branch,
        )
        .await;
    });
    Ok(sse_response(rx))
}

/// Stream remaining updates after answering a parked permission until idle.
#[allow(clippy::too_many_arguments)]
async fn drive_resume(
    st: AppState,
    emitter: RunEmitter,
    handle: Arc<AcpHandle>,
    session_record_id: String,
    mut rx: broadcast::Receiver<Value>,
    thread_id: String,
    conversation_id: String,
    decision_notes: Vec<(String, Value)>,
    resume_message_id: Option<String>,
    frontend_tools: Vec<Value>,
    branch: BranchContext,
) {
    let run_id = emitter.run_id.clone();
    // Live continuation needs a fresh message id: react-ag-ui drops
    // TEXT_MESSAGE_CONTENT for an already-completed message id.
    // Persistence merges into the parked message, so reload shows a
    // single assistant message for the whole prompt.
    let message_id = new_id();
    let persist_message_id = resume_message_id.unwrap_or_else(|| message_id.clone());
    let mut upd_state = UpdateState {
        frontend_tools: frontend_tool_names(&frontend_tools),
        ..Default::default()
    };
    // The decision itself is part of the durable record (muted note in
    // the timeline, live and after reload).
    for (note_name, note) in decision_notes {
        if let (Some(tc), Some(title)) = (note["toolCallId"].as_str(), note["toolTitle"].as_str()) {
            upd_state.known_tools.insert(
                tc.to_string(),
                (
                    title.to_string(),
                    note["toolKind"].as_str().unwrap_or("other").to_string(),
                ),
            );
        }
        upd_state.push_data_part(&note_name, note.clone());
        emitter
            .emit(json!({"type":"CUSTOM","name":note_name,"value":note}))
            .await;
    }
    // Wait for the agent to finish the SAME session/prompt. The old
    // 1.5s-idle break lost continuations when the agent took longer
    // than that after approval — LI approved, nothing arrived, and he
    // had to rerun the prompt. Idle fallback only when no prompt
    // channel was parked (e.g. server restart mid-approval).
    let mut prompt_done = st.acp.lock().await.prompt_done.remove(&session_record_id);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(180);
    let mut idle = tokio::time::Instant::now() + std::time::Duration::from_millis(1500);
    let mut parked = false;
    let has_prompt = prompt_done.is_some();
    loop {
        tokio::select! {
            ev = rx.recv() => {
                let Ok(msg) = ev else { break };
                idle = tokio::time::Instant::now() + std::time::Duration::from_millis(1500);
                if msg["method"] == "session/update" {
                    record_usage_event(&st.pool, &run_id, &conversation_id,
                        &session_record_id, &msg["params"]["update"]).await;
                    emit_update(&emitter, &msg["params"]["update"], &message_id, &mut upd_state).await;
                    maybe_capture_artifact(&st, &emitter, &conversation_id, &msg["params"]["update"], &mut upd_state).await;
                    emit_activity(&emitter, &handle).await;
                } else if msg["method"] == "session/request_permission" {
                    // A follow-up permission during resume must surface
                    // as HITL too, never be dropped on the floor.
                    if handle_permission_request(&st, &emitter, &handle,
                        &session_record_id, &conversation_id, &thread_id,
                        &msg, &message_id, &mut upd_state).await {
                        parked = true;
                        break;
                    }
                } else if msg["method"] == "elicitation/create"
                    && handle_elicitation_request(&st, &emitter, &handle,
                        &session_record_id, &conversation_id, &thread_id,
                        &msg, &message_id, &mut upd_state).await
                {
                    parked = true;
                    break;
                }
            }
            done = async {
                match prompt_done.as_mut() {
                    Some(rx) => rx.await.ok(),
                    None => std::future::pending().await,
                }
            } => {
                let _ = done;
                // Drain trailing updates, then finish.
                while let Ok(msg) = rx.try_recv() {
                    if msg["method"] == "session/update" {
                        record_usage_event(&st.pool, &run_id, &conversation_id,
                            &session_record_id, &msg["params"]["update"]).await;
                        emit_update(&emitter, &msg["params"]["update"], &message_id, &mut upd_state).await;
                        maybe_capture_artifact(&st, &emitter, &conversation_id, &msg["params"]["update"], &mut upd_state).await;
                    }
                }
                break;
            }
            _ = tokio::time::sleep_until(if has_prompt { deadline } else { idle.min(deadline) }) => { break; }
        }
        if tokio::time::Instant::now() > deadline {
            break;
        }
    }
    if parked {
        if let Some(done_rx) = prompt_done {
            st.acp
                .lock()
                .await
                .prompt_done
                .insert(session_record_id.clone(), done_rx);
        }
    }
    for event in upd_state.finish(&message_id) {
        emitter.emit(event).await;
    }
    // Assistant parent = parked message's parent (the user prompt),
    // when the parked row is known; branch comes from the parent run.
    let mut branch = branch;
    if branch.parent_message_id.is_none() {
        branch.parent_message_id = fetch_one(
            &st.pool,
            "SELECT parent_message_id FROM messages WHERE id=?",
            &[json!(persist_message_id.clone())],
        )
        .await
        .ok()
        .flatten()
        .and_then(|r| r["parent_message_id"].as_str().map(str::to_string));
    }
    persist_assistant_message(
        &st,
        &conversation_id,
        &run_id,
        &persist_message_id,
        &upd_state.text_acc.clone(),
        &upd_state.parts.clone(),
        &branch,
    )
    .await;
    backfill_tool_results(&st, &conversation_id, &persist_message_id, &upd_state.parts).await;
    if parked {
        return; // interrupt already emitted; run waits for approval
    }
    move_token(&st, &run_id, "done", "completed").await;
    let _ = execute(
        &st.pool,
        "UPDATE runs SET status='completed', completed_at=? WHERE id=?",
        &[json!(now_rfc3339()), json!(run_id)],
    )
    .await;
    let outcome = json!({"type":"success"});
    emitter
        .emit(
            json!({"type":"RUN_FINISHED","threadId":thread_id,"runId":run_id,
        "outcome":outcome}),
        )
        .await;
}

/// Copy tool results from a resume message into earlier messages of the
/// same conversation whose matching tool-call part has no result yet
/// (the parked approval message), so hydration shows it settled.
async fn backfill_tool_results(
    st: &AppState,
    conversation_id: &str,
    exclude_message_id: &str,
    parts: &[Value],
) {
    let results: Vec<(&str, &Value, bool)> = parts
        .iter()
        .filter(|p| p["type"] == "tool-call" && !p["result"].is_null())
        .filter_map(|p| {
            p["toolCallId"]
                .as_str()
                .map(|tc| (tc, &p["result"], p["isError"] == true))
        })
        .collect();
    if results.is_empty() {
        return;
    }
    let Ok(rows) = fetch_all(
        &st.pool,
        "SELECT id, parts_json FROM messages WHERE conversation_id=? AND id<>? AND parts_json IS NOT NULL",
        &[json!(conversation_id), json!(exclude_message_id)],
    )
    .await
    else {
        return;
    };
    for row in rows {
        let Some(mut old) = row["parts_json"].as_array().cloned() else {
            continue;
        };
        let mut changed = false;
        for part in old.iter_mut() {
            if part["type"] != "tool-call" || !part["result"].is_null() {
                continue;
            }
            if let Some((_, result, failed)) = results
                .iter()
                .find(|(tc, _, _)| Some(*tc) == part["toolCallId"].as_str())
            {
                part["result"] = (*result).clone();
                if *failed {
                    part["isError"] = json!(true);
                }
                changed = true;
            }
        }
        if changed {
            let _ = execute(
                &st.pool,
                "UPDATE messages SET parts_json=? WHERE id=?",
                &[json!(Value::Array(old).to_string()), row["id"].clone()],
            )
            .await;
        }
    }
}

/// Steer: POST /api/v1/conversations/{id}/steer {text}.
/// A live LLM loop (direct-LLM chat incl. continue/resume runs,
/// workflow agent_task) registers an inbox for the whole run —
/// from before tool preparation until settle — and the message
/// injects at the next turn boundary (never aborts a running
/// tool/provider call).
///
/// No inbox is NOT a failure (LI 2026-12-28 STEER FAILED 409):
/// the run may have just settled, started before a server
/// restart (replay only), be an ACP/plain-completion/autonomous
/// loop with no turn boundary, or belong to another profile than
/// the one now selected. The endpoint answers 202 mode=queue
/// with the reason and the client auto-queues the message as the
/// next prompt, labelled — never a dead-end error chip.
/// Heuristic coordinator for Auto mode fallback (model classify
/// first when a direct-LLM profile is available). Explicit
/// Queue/Steer/Parallel never guess; Auto is opt-in and the
/// user takes responsibility for a wrong guess (LI 2026-12-30).
pub fn classify_dispatch(text: &str) -> (&'static str, &'static str) {
    let t = text.trim().to_ascii_lowercase();
    let steer_cues = [
        "instead",
        "wait",
        "stop",
        "actually",
        "also fix",
        "change ",
        "don't",
        "do not",
        "rather",
        "correction",
        "i meant",
    ];
    if steer_cues.iter().any(|c| t.starts_with(c) || t.contains(c)) {
        return ("steer", "reads as a correction to the current task");
    }
    let queue_cues = [
        "then ",
        "after that",
        "afterwards",
        "next,",
        "once done",
        "when finished",
        "follow up",
        "follow-up",
    ];
    if queue_cues.iter().any(|c| t.starts_with(c) || t.contains(c)) {
        return ("queue", "reads as dependent on the current result");
    }
    ("parallel", "reads as an independent task")
}

async fn spawn_parallel_run(
    st: &AppState,
    conversation_id: &str,
    profile_id: &str,
    text: &str,
) -> Result<String, ApiError> {
    let conv = fetch_one(
        &st.pool,
        "SELECT * FROM conversations WHERE id=?",
        &[json!(conversation_id)],
    )
    .await?
    .ok_or_else(|| not_found("conversation"))?;
    let profile = fetch_one(
        &st.pool,
        "SELECT * FROM profiles WHERE id=? ORDER BY revision DESC LIMIT 1",
        &[json!(profile_id)],
    )
    .await?
    .ok_or_else(|| not_found("profile"))?;
    if profile["executor_kind"].as_str() != Some("llm") {
        return Err(bad("parallel mode requires a direct-LLM profile in v1 \
             (ACP session is single-prompt)"));
    }
    let run_id = new_id();
    let input = json!({
        "threadId": conversation_id,
        "runId": run_id,
        "messages": [{
            "id": new_id(), "role": "user",
            "content": format!(
                "[Parallel task — independent of the main run] {text}"),
        }],
        "forwardedProps": { "conversationId": conversation_id },
    });
    // run_llm_profile_ag_ui spawns the loop and returns the SSE
    // response; dropping it is safe (emitter persists every
    // event, send to a dropped receiver errors immediately).
    let _response = run_llm_profile_ag_ui(
        st.clone(),
        None,
        conversation_id.to_string(),
        run_id.clone(),
        conversation_id.to_string(),
        conv,
        profile,
        input,
        true,
    )
    .await?;
    Ok(run_id)
}

/// Parallel mode: independent background prompt in the same
/// conversation, concurrent with the main run. Result persists
/// as labelled messages; client card polls run status.
pub async fn parallel_conversation(
    State(st): State<AppState>,
    Path(conversation_id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    let text = body["text"].as_str().unwrap_or("").trim().to_string();
    if text.is_empty() {
        return Err(bad("parallel text is required"));
    }
    let profile_id = body["profile_id"].as_str().unwrap_or("default");
    let run_id = spawn_parallel_run(&st, &conversation_id, profile_id, &text).await?;
    Ok(Json(json!({
        "accepted": true, "mode": "parallel", "run_id": run_id,
        "applies": "started now, concurrent with the main run",
    }))
    .into_response())
}

/// Auto mode: coordinator classifies steer/queue/parallel
/// (profile model first, heuristic fallback), then executes
/// steer/parallel server-side; queue returns to the client
/// runtime queue. Opt-in: a wrong guess is the user's risk,
/// stated in the UI.
pub async fn dispatch_conversation(
    State(st): State<AppState>,
    Path(conversation_id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    let text = body["text"].as_str().unwrap_or("").trim().to_string();
    if text.is_empty() {
        return Err(bad("dispatch text is required"));
    }
    let profile_id = body["profile_id"].as_str().unwrap_or("default").to_string();
    let (mut mode, mut reason) = classify_dispatch(&text);
    let mut source = "heuristic";
    // Model classify when a direct-LLM profile is available.
    if let Ok(Some(profile)) = fetch_one(
        &st.pool,
        "SELECT * FROM profiles WHERE id=? ORDER BY revision DESC LIMIT 1",
        &[json!(profile_id.clone())],
    )
    .await
    {
        if profile["executor_kind"].as_str() == Some("llm") {
            if let Ok(cfg) = crate::llm::LlmConfig::from_profile(&profile) {
                let messages = vec![
                    json!({"role": "system", "content":
                        "Classify a user message sent while an agent task is \
                         running. Reply with exactly one word: steer (correction \
                         to current task), queue (dependent follow-up, after \
                         current task), or parallel (independent task, start now)."}),
                    json!({"role": "user", "content": text.clone()}),
                ];
                if let Ok((mut rx, _handle)) = crate::llm::stream_chat(&cfg, messages) {
                    let mut out = String::new();
                    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
                    while tokio::time::Instant::now() < deadline {
                        match tokio::time::timeout(std::time::Duration::from_secs(15), rx.recv())
                            .await
                        {
                            Ok(Some(crate::llm::LlmStreamEvent::Delta(d))) => {
                                out.push_str(&d);
                                if out.len() > 40 {
                                    break;
                                }
                            }
                            _ => break,
                        }
                    }
                    let word = out.trim().to_ascii_lowercase();
                    for candidate in ["steer", "queue", "parallel"] {
                        if word.contains(candidate) {
                            mode = candidate;
                            reason = "coordinator model classification";
                            source = "model";
                            break;
                        }
                    }
                }
            }
        }
    }
    match mode {
        "parallel" => {
            let run_id = spawn_parallel_run(&st, &conversation_id, &profile_id, &text).await?;
            Ok(Json(json!({
                "accepted": true, "mode": "parallel", "run_id": run_id,
                "reason": reason, "source": source,
            }))
            .into_response())
        }
        "steer" => {
            let entry = st
                .llm_steer
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&conversation_id)
                .cloned();
            match entry {
                Some((run_id, inbox)) => {
                    let id = new_id();
                    let pending = crate::llm_tools::steer_push(
                        &inbox,
                        crate::llm_tools::SteerMessage {
                            id: id.clone(),
                            text,
                        },
                    );
                    Ok(Json(json!({
                        "accepted": true, "mode": "steer", "id": id,
                        "run_id": run_id, "pending": pending,
                        "reason": reason, "source": source,
                    }))
                    .into_response())
                }
                None => Ok(Json(json!({
                    "accepted": false, "mode": "queue",
                    "reason": "no steer channel for the active run",
                    "source": source,
                }))
                .into_response()),
            }
        }
        _ => Ok(Json(json!({
            "accepted": false, "mode": "queue",
            "reason": reason, "source": source,
        }))
        .into_response()),
    }
}

/// Auto profile routing (LI 2026-12-30, docs/AUTO-PROFILE.md):
/// planning -> strongest planner, coding -> weakest adequate
/// coder (local first), repeated failures escalate strength.
pub fn profile_strength(p: &Value) -> i64 {
    if let Some(s) = p["strength"].as_i64() {
        return s.clamp(1, 5);
    }
    match p["executor_kind"].as_str() {
        Some("llm") => match p["llm_preset"].as_str() {
            Some("omlx" | "mlx-lm" | "ollama" | "lm-studio") => 2,
            _ => 4,
        },
        Some("workflow") => 1,
        _ => 4, // ACP agents (opencode/copilot/...)
    }
}

pub fn profile_roles(p: &Value) -> Vec<&'static str> {
    match p["auto_role"].as_str() {
        Some("planner") => vec!["planner"],
        Some("coder") => vec!["coder"],
        Some("reviewer") => vec!["reviewer", "planner"],
        Some("any") => vec!["planner", "coder", "reviewer"],
        _ => {
            if p["executor_kind"].as_str() == Some("llm") && profile_strength(p) <= 2 {
                vec!["coder"]
            } else if p["executor_kind"].as_str() == Some("workflow") {
                vec![]
            } else {
                vec!["planner", "coder", "reviewer"]
            }
        }
    }
}

pub fn classify_phase(text: &str) -> &'static str {
    let t = text.to_ascii_lowercase();
    let planning = [
        "plan",
        "design",
        "architect",
        "review",
        "strategy",
        "approach",
        "trade-off",
        "tradeoff",
        "investigate",
        "root cause",
        "why does",
        "should we",
        "proposal",
    ];
    if planning.iter().any(|c| t.contains(c)) {
        "planning"
    } else {
        "coding"
    }
}

/// Pure router: (profiles, phase, min_strength) -> chosen id.
pub fn route_profile(profiles: &[Value], phase: &str, min_strength: i64) -> Option<String> {
    let candidates: Vec<&Value> = profiles
        .iter()
        .filter(|p| p["executor_kind"].as_str() != Some("workflow"))
        .filter(|p| profile_strength(p) >= min_strength)
        .collect();
    let pool: Vec<&Value> = if candidates.is_empty() {
        profiles
            .iter()
            .filter(|p| p["executor_kind"].as_str() != Some("workflow"))
            .collect()
    } else {
        candidates
    };
    if pool.is_empty() {
        return profiles
            .first()
            .and_then(|p| p["id"].as_str().map(str::to_string));
    }
    let chosen = if phase == "planning" {
        pool.iter()
            .filter(|p| profile_roles(p).contains(&"planner"))
            .max_by_key(|p| profile_strength(p))
            .or_else(|| pool.iter().max_by_key(|p| profile_strength(p)))
    } else {
        // Weakest adequate coder; local LLM first on ties.
        pool.iter()
            .filter(|p| profile_roles(p).contains(&"coder"))
            .min_by_key(|p| {
                (
                    profile_strength(p),
                    if p["executor_kind"].as_str() == Some("llm") {
                        0
                    } else {
                        1
                    },
                )
            })
            .or_else(|| pool.iter().min_by_key(|p| profile_strength(p)))
    };
    chosen.and_then(|p| p["id"].as_str().map(str::to_string))
}

async fn resolve_auto_profile(
    st: &AppState,
    conversation_id: &str,
    prompt_text: &str,
) -> Option<(Value, String)> {
    let profiles = fetch_all(
        &st.pool,
        "SELECT * FROM profiles WHERE revision = \
         (SELECT MAX(revision) FROM profiles p2 WHERE p2.id = profiles.id)",
        &[],
    )
    .await
    .ok()?;
    // Escalation: >=2 of last 3 runs failed.
    let recent = fetch_all(
        &st.pool,
        "SELECT status, profile_id FROM runs WHERE conversation_id=? \
         ORDER BY created_at DESC LIMIT 3",
        &[json!(conversation_id)],
    )
    .await
    .unwrap_or_default();
    let failures = recent
        .iter()
        .filter(|r| r["status"].as_str() == Some("failed"))
        .count();
    let mut min_strength = 1;
    let mut reason = String::new();
    if failures >= 2 {
        if let Some(last_failed) = recent
            .iter()
            .find(|r| r["status"].as_str() == Some("failed"))
        {
            let pid = last_failed["profile_id"].as_str().unwrap_or("");
            if let Some(p) = profiles.iter().find(|p| p["id"].as_str() == Some(pid)) {
                min_strength = profile_strength(p) + 1;
                reason = format!(
                    "escalated after {failures} recent failures \
                     (min strength {min_strength})"
                );
            }
        }
    }
    // RSI coordinator (docs/RSI-COORDINATOR.md): deterministic
    // stall/refutation verdict over recent events escalates
    // even when runs "succeed" (Qwen resize/drag episode).
    {
        let analysis = crate::rsi::analyze_conversation(st, conversation_id).await;
        let bump = analysis.escalation_bump();
        if bump > 0 {
            if let Some(last) = recent.first() {
                let pid = last["profile_id"].as_str().unwrap_or("");
                if let Some(p) = profiles.iter().find(|p| p["id"].as_str() == Some(pid)) {
                    let target = profile_strength(p) + bump as i64;
                    if target > min_strength {
                        min_strength = target;
                        reason = format!(
                            "RSI coordinator: {} (min strength {})",
                            analysis.ledger, min_strength
                        );
                    }
                }
            }
        }
    }
    // Wrong-answer struggle (LI 2026-12-30): a run can succeed
    // with a wrong answer (fake profile). Repeated correction
    // cues in recent user messages count as failures too.
    if min_strength == 1 {
        let recent_user = fetch_all(
            &st.pool,
            "SELECT content_json FROM messages              WHERE conversation_id=? AND role='user'              ORDER BY sequence DESC LIMIT 4",
            &[json!(conversation_id)],
        ).await.unwrap_or_default();
        let cues = [
            "wrong",
            "incorrect",
            "not correct",
            "try again",
            "still wrong",
            "that's not",
            "thats not",
            "no,",
            "fail",
        ];
        let corrections = recent_user
            .iter()
            .filter(|m| {
                let text = m["content_json"].to_string().to_ascii_lowercase();
                cues.iter().any(|c| text.contains(c))
            })
            .count();
        let current_is_correction = {
            let t = prompt_text.to_ascii_lowercase();
            cues.iter().any(|c| t.contains(c))
        };
        if corrections + usize::from(current_is_correction) >= 2 {
            if let Some(last) = recent.first() {
                let pid = last["profile_id"].as_str().unwrap_or("");
                if let Some(p) = profiles.iter().find(|p| p["id"].as_str() == Some(pid)) {
                    min_strength = profile_strength(p) + 1;
                    reason = format!(
                        "escalated after repeated corrections                          (min strength {min_strength})");
                }
            }
        }
    }
    let phase = classify_phase(prompt_text);
    if reason.is_empty() {
        reason = format!("auto: {phase} task");
    }
    // Quota cooldowns: exclude profiles whose agent/provider
    // returned quota/limit errors; switch to another ACP/LLM.
    let cooled = crate::rsi::cooled_profiles();
    let available: Vec<Value> = profiles
        .iter()
        .filter(|p| !cooled.contains(&p["id"].as_str().unwrap_or("").to_string()))
        .cloned()
        .collect();
    let pool = if available.is_empty() {
        &profiles
    } else {
        if !cooled.is_empty() {
            reason = format!("{reason}; quota-cooled excluded: {}", cooled.join(", "));
        }
        &available
    };
    // RSI task-kind routing (parity with workflow/delegate):
    // bottleneck kinds (extraction/script/review/…) prefer an
    // available ACP profile (copilot/opencode/antigravity,
    // UCB-ranked); media kinds stay local. Escalation
    // (min_strength) still applies on top.
    let task_kind = raxor_workflow::rsi::classify_task_kind(prompt_text);
    let available_acp = crate::acp_proxy::available_acp_providers(st).await;
    let acp_profile_ids: Vec<String> = pool
        .iter()
        .filter(|p| {
            p["executor_kind"].as_str() != Some("llm")
                && p["executor_kind"].as_str() != Some("workflow")
                && available_acp
                    .iter()
                    .any(|a| Some(a.as_str()) == p["agent_id"].as_str())
        })
        .filter_map(|p| p["agent_id"].as_str().map(str::to_string))
        .collect();
    let decision =
        crate::telemetry::routing_decision(st, prompt_text, Some(task_kind), &acp_profile_ids)
            .await;
    let preferred_id: Option<String> = if decision.target == "acp" {
        pool.iter()
            .find(|p| {
                p["agent_id"].as_str() == decision.provider_id.as_deref()
                    && profile_strength(p) >= min_strength
            })
            .and_then(|p| p["id"].as_str().map(str::to_string))
    } else if raxor_workflow::rsi::LOCAL_ONLY_KINDS.contains(&task_kind) {
        pool.iter()
            .filter(|p| p["executor_kind"].as_str() == Some("llm"))
            .min_by_key(|p| profile_strength(p))
            .and_then(|p| p["id"].as_str().map(str::to_string))
    } else {
        None
    };
    let chosen_id = match preferred_id {
        Some(id) => {
            reason = format!(
                "{reason}; rsi task_kind={task_kind} bucket={} -> {} ({})",
                decision.bucket_key, decision.target, decision.evidence
            );
            id
        }
        None => route_profile(pool, phase, min_strength)?,
    };
    let profile = profiles
        .into_iter()
        .find(|p| p["id"].as_str() == Some(chosen_id.as_str()))?;
    Some((profile, reason))
}

pub async fn steer_conversation(
    State(st): State<AppState>,
    Path(conversation_id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    let text = body["text"].as_str().unwrap_or("").trim().to_string();
    if text.is_empty() {
        return Err(bad("steer text is required"));
    }
    let conv = fetch_one(
        &st.pool,
        "SELECT id FROM conversations WHERE id = ?",
        &[json!(conversation_id.clone())],
    )
    .await?;
    if conv.is_none() {
        return Err(not_found("conversation"));
    }
    let entry = st
        .llm_steer
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&conversation_id)
        .cloned();
    let Some((run_id, inbox)) = entry else {
        let active = fetch_one(
            &st.pool,
            "SELECT id, status FROM runs WHERE conversation_id = ? \
             AND status IN ('running','waiting_approval','cancel_requested') \
             ORDER BY created_at DESC LIMIT 1",
            &[json!(conversation_id.clone())],
        )
        .await
        .ok()
        .flatten();
        // Serverless: run may live on another instance with no
        // shared inbox. Persist steer as DB signal; the loop
        // drains run_signals at turn boundaries.
        if let Some(active_row) = &active {
            let id = new_id();
            let _ = execute(
                &st.pool,
                "INSERT INTO run_signals                  (id, conversation_id, run_id, kind, payload_json, created_at)                  VALUES (?,?,?,?,?,?)",
                &[json!(id), json!(conversation_id.clone()),
                  active_row["id"].clone(), json!("steer"),
                  json!(json!({"text": text}).to_string()),
                  json!(now_rfc3339())],
            ).await;
            return Ok(Json(json!({
                "accepted": true, "mode": "steer", "id": id,
                "applies": "via DB signal at next turn boundary",
            }))
            .into_response());
        }
        let reason = if active.is_some() {
            "the active run has no steer channel (ACP, plain \
             completion, autonomous loop, or it started before a \
             server restart)"
        } else {
            "no direct-LLM run is active (it may have just \
             finished)"
        };
        return Ok((
            StatusCode::ACCEPTED,
            Json(json!({
                "accepted": false,
                "mode": "queue",
                "reason": reason,
                "active_run_id": active
                    .as_ref().map(|r| r["id"].clone())
                    .unwrap_or(Value::Null),
                "applies": "queued as the next prompt; sends when \
                            the current run finishes",
            })),
        )
            .into_response());
    };
    let id = new_id();
    let pending = crate::llm_tools::steer_push(
        &inbox,
        crate::llm_tools::SteerMessage {
            id: id.clone(),
            text,
        },
    );
    Ok(Json(json!({
        "accepted": true,
        "mode": "steer",
        "id": id,
        "run_id": run_id,
        "pending": pending,
        "applies": "next turn boundary (running tool/provider \
                    call is not aborted)",
    }))
    .into_response())
}

pub async fn get_run(State(st): State<AppState>, Path(run_id): Path<String>) -> ApiResult {
    let run = fetch_one(
        &st.pool,
        "SELECT * FROM runs WHERE id = ?",
        &[json!(run_id)],
    )
    .await?
    .ok_or_else(|| not_found("run"))?;
    Ok(Json(run).into_response())
}

pub async fn cancel_run(State(st): State<AppState>, Path(run_id): Path<String>) -> ApiResult {
    let run = fetch_one(
        &st.pool,
        "SELECT * FROM runs WHERE id = ?",
        &[json!(run_id.clone())],
    )
    .await?
    .ok_or_else(|| not_found("run"))?;
    if matches!(
        run["status"].as_str(),
        Some("completed" | "failed" | "cancelled")
    ) {
        return Ok(Json(run).into_response());
    }
    execute(
        &st.pool,
        "UPDATE runs SET status='cancel_requested' WHERE id=?",
        &[json!(run_id.clone())],
    )
    .await?;
    let session_record = st
        .acp
        .lock()
        .await
        .run_sessions
        .get(&run_id)
        .cloned()
        .or_else(|| run["acp_session_id"].as_str().map(|s| s.to_string()));
    if let Some(sr) = session_record {
        let handle = st.acp.lock().await.sessions.get(&sr).cloned();
        if let Some(h) = handle {
            let sid = h.acp_session_id.lock().await.clone().unwrap_or_default();
            h.notify("session/cancel", json!({"sessionId": sid})).await;
        }
    }
    move_token(&st, &run_id, "cancelled", "cancelled").await;
    let row = fetch_one(
        &st.pool,
        "SELECT * FROM runs WHERE id = ?",
        &[json!(run_id)],
    )
    .await?;
    Ok(Json(row.unwrap_or(json!({}))).into_response())
}

/// Ensure conversation + ACP session for (conversation, profile) without
/// starting a run, so the UI can populate slash commands / mode / config
/// selectors before the first prompt. Returns the folded session state.
async fn ensure_conversation_session(
    st: &AppState,
    conversation_id: &str,
    profile_id: &str,
) -> Result<Arc<AcpHandle>, ApiError> {
    ensure_conversation_session_ws(st, conversation_id, profile_id, None).await
}

async fn ensure_conversation_session_ws(
    st: &AppState,
    conversation_id: &str,
    profile_id: &str,
    workspace_id: Option<&str>,
) -> Result<Arc<AcpHandle>, ApiError> {
    let conv = fetch_one(
        &st.pool,
        "SELECT * FROM conversations WHERE id=?",
        &[json!(conversation_id)],
    )
    .await?;
    if conv.is_none() {
        let now = now_rfc3339();
        execute(
            &st.pool,
            "INSERT INTO conversations (id,title,status,created_at,updated_at) VALUES (?,?,?,?,?)",
            &[
                json!(conversation_id),
                json!("New conversation"),
                json!("active"),
                json!(now),
                json!(now),
            ],
        )
        .await?;
    }
    bind_workspace(st, conversation_id, workspace_id)
        .await
        .map_err(|e| bad(e.to_string()))?;
    let profile = fetch_one(
        &st.pool,
        "SELECT * FROM profiles WHERE id=? ORDER BY revision DESC LIMIT 1",
        &[json!(profile_id)],
    )
    .await?
    .ok_or_else(|| not_found("profile"))?;
    let agent_id = profile["agent_id"].as_str().unwrap_or("fake").to_string();
    // Seed/mode/config act on the conversation's active branch.
    let active_branch = fetch_one(
        &st.pool,
        "SELECT active_branch_id FROM conversations WHERE id=?",
        &[json!(conversation_id)],
    )
    .await
    .ok()
    .flatten()
    .and_then(|r| r["active_branch_id"].as_str().map(str::to_string))
    .unwrap_or_else(|| MAIN_BRANCH.to_string());
    let session_record_id =
        resolve_session_record(st, conversation_id, &agent_id, &active_branch, None, None)
            .await
            .map_err(|e| err(StatusCode::BAD_GATEWAY, humanize_acp_error(&e.to_string())))?;
    ensure_session(st, &session_record_id)
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, humanize_acp_error(&e.to_string())))
}

/// Profile row for the ACP session endpoints, when it is a direct
/// LLM profile. Selecting an LLM profile must never seed an ACP
/// session: the session-state endpoint answers from the profile
/// (model pill) and mode/config are rejected as ACP-only concepts.
async fn llm_profile_for(st: &AppState, profile_id: &str) -> Option<Value> {
    fetch_one(
        &st.pool,
        "SELECT * FROM profiles WHERE id=? ORDER BY revision DESC LIMIT 1",
        &[json!(profile_id)],
    )
    .await
    .ok()
    .flatten()
    .filter(|p| p["executor_kind"].as_str() == Some("llm"))
}

pub async fn acp_session_state(
    State(st): State<AppState>,
    Path(conversation_id): Path<String>,
    Json(input): Json<Value>,
) -> ApiResult {
    let profile_id = input["profileId"].as_str().unwrap_or("default");
    if let Some(profile) = llm_profile_for(&st, profile_id).await {
        // No ACP session is seeded for LLM profiles; expose the
        // model from the profile for the composer pill.
        let state = json!({
            "plan": [], "acp": {},
            "executorKind": "llm",
            "model": profile["llm_model"],
            "llm": {
                "preset": profile["llm_preset"],
                "baseUrl": profile["llm_base_url"],
                "model": profile["llm_model"],
                "tools": crate::llm_tools::tools_config_from_profile(&profile)
                    .map(|c| json!({
                        "enabled": c.enabled,
                        "builtin": c.builtin,
                        "mcpServers": c.mcp_servers.iter()
                            .filter(|m| m.enabled)
                            .map(|m| m.name.clone()).collect::<Vec<_>>(),
                    }))
                    .unwrap_or_else(|e| json!({"enabled": false, "error": e})),
            },
        });
        return Ok(Json(json!({"state": state})).into_response());
    }
    let handle = ensure_conversation_session_ws(
        &st,
        &conversation_id,
        profile_id,
        input["workspaceId"].as_str(),
    )
    .await?;
    // Give the agent a beat to emit available_commands_update after
    // session/new (Copilot does); folded state is returned either way.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let state = handle.session_state.lock().await.clone();
    Ok(Json(json!({"state": state})).into_response())
}

pub async fn acp_set_mode(
    State(st): State<AppState>,
    Path(conversation_id): Path<String>,
    Json(input): Json<Value>,
) -> ApiResult {
    let profile_id = input["profileId"].as_str().unwrap_or("default");
    if llm_profile_for(&st, profile_id).await.is_some() {
        return Err(bad(
            "llm profiles have no ACP mode; edit the profile's llm_* fields instead",
        ));
    }
    let mode_id = input["modeId"]
        .as_str()
        .ok_or_else(|| bad("modeId required"))?;
    let handle = ensure_conversation_session(&st, &conversation_id, profile_id).await?;
    let sid = handle
        .acp_session_id
        .lock()
        .await
        .clone()
        .unwrap_or_default();
    handle
        .request(
            "session/set_mode",
            json!({"sessionId": sid, "modeId": mode_id}),
        )
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, humanize_acp_error(&e.to_string())))?;
    // Optimistic fold; agent's current_mode_update confirms.
    fold_session_update(
        &mut *handle.session_state.lock().await,
        &json!({"sessionUpdate":"current_mode_update","currentModeId":mode_id}),
    );
    handle.persist_state().await;
    let state = handle.session_state.lock().await.clone();
    Ok(Json(json!({"state": state})).into_response())
}

pub async fn acp_set_config(
    State(st): State<AppState>,
    Path(conversation_id): Path<String>,
    Json(input): Json<Value>,
) -> ApiResult {
    let profile_id = input["profileId"].as_str().unwrap_or("default");
    if llm_profile_for(&st, profile_id).await.is_some() {
        return Err(bad(
            "llm profiles have no ACP config; edit the profile's llm_* fields instead",
        ));
    }
    let config_id = input["configId"]
        .as_str()
        .ok_or_else(|| bad("configId required"))?;
    let handle = ensure_conversation_session(&st, &conversation_id, profile_id).await?;
    let sid = handle
        .acp_session_id
        .lock()
        .await
        .clone()
        .unwrap_or_default();
    let result = handle
        .request(
            "session/set_config_option",
            json!({"sessionId": sid, "configId": config_id, "value": input["value"]}),
        )
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, humanize_acp_error(&e.to_string())))?;
    if result["configOptions"].is_array() {
        fold_session_update(
            &mut *handle.session_state.lock().await,
            &json!({"sessionUpdate":"config_option_update",
                    "configOptions": result["configOptions"]}),
        );
        handle.persist_state().await;
    }
    let state = handle.session_state.lock().await.clone();
    Ok(Json(json!({"state": state})).into_response())
}

#[cfg(test)]
mod tests {
    use super::coalesce_replay;
    use serde_json::json;

    #[test]
    fn coalesce_replay_merges_deltas_and_superseded_state() {
        let ev = vec![
            (
                1,
                "TEXT_MESSAGE_CONTENT".into(),
                json!({"type":"TEXT_MESSAGE_CONTENT","messageId":"m","delta":"he"}),
            ),
            (
                2,
                "TEXT_MESSAGE_CONTENT".into(),
                json!({"type":"TEXT_MESSAGE_CONTENT","messageId":"m","delta":"llo"}),
            ),
            (
                3,
                "STATE_DELTA".into(),
                json!({"type":"STATE_DELTA","delta":[{"op":"add","path":"/context","value":1}]}),
            ),
            (
                4,
                "CUSTOM".into(),
                json!({"type":"CUSTOM","name":"raxor.prefill","value":1}),
            ),
            (
                5,
                "STATE_DELTA".into(),
                json!({"type":"STATE_DELTA","delta":[{"op":"add","path":"/context","value":2}]}),
            ),
            (
                6,
                "CUSTOM".into(),
                json!({"type":"CUSTOM","name":"raxor.prefill","value":2}),
            ),
            (
                7,
                "RUN_FINISHED".into(),
                json!({"type":"RUN_FINISHED","threadId":"t","runId":"r"}),
            ),
        ];
        let out = coalesce_replay(ev);
        assert_eq!(out.len(), 4);
        assert_eq!(out[0].2["delta"], "hello");
        assert_eq!(out[0].0, 2);
        assert_eq!(out[1].2["delta"][0]["value"], 2);
        assert_eq!(out[3].2["type"], "RUN_FINISHED");
    }

    #[test]
    fn coalesce_replay_snapshot_preserves_visible_custom() {
        // Non-adjacent deltas merge by id; visible CUSTOM notes
        // (compaction x2, approval) are preserved verbatim; only
        // transient prefill collapses to the latest.
        let ev = vec![
            (
                1,
                "REASONING_MESSAGE_CONTENT".into(),
                json!({"type":"REASONING_MESSAGE_CONTENT","messageId":"r1","delta":"think "}),
            ),
            (
                2,
                "TOOL_CALL_START".into(),
                json!({"type":"TOOL_CALL_START","toolCallId":"t1","toolCallName":"bash"}),
            ),
            (
                3,
                "TOOL_CALL_ARGS".into(),
                json!({"type":"TOOL_CALL_ARGS","toolCallId":"t1","delta":"{\"cmd\":"}),
            ),
            (
                4,
                "CUSTOM".into(),
                json!({"type":"CUSTOM","name":"raxor.compaction","value":{"detail":"a"}}),
            ),
            (
                5,
                "REASONING_MESSAGE_CONTENT".into(),
                json!({"type":"REASONING_MESSAGE_CONTENT","messageId":"r1","delta":"more"}),
            ),
            (
                6,
                "TOOL_CALL_ARGS".into(),
                json!({"type":"TOOL_CALL_ARGS","toolCallId":"t1","delta":"\"ls\"}"}),
            ),
            (
                7,
                "CUSTOM".into(),
                json!({"type":"CUSTOM","name":"raxor.compaction","value":{"detail":"b"}}),
            ),
            (
                8,
                "CUSTOM".into(),
                json!({"type":"CUSTOM","name":"raxor.approval.requested","value":{"id":"a1"}}),
            ),
            (
                9,
                "CUSTOM".into(),
                json!({"type":"CUSTOM","name":"raxor.prefill","value":1}),
            ),
            (
                10,
                "CUSTOM".into(),
                json!({"type":"CUSTOM","name":"raxor.prefill","value":2}),
            ),
        ];
        let out = coalesce_replay(ev);
        let types: Vec<&str> = out.iter().map(|e| e.2["type"].as_str().unwrap()).collect();
        assert_eq!(
            types,
            [
                "REASONING_MESSAGE_CONTENT",
                "TOOL_CALL_START",
                "TOOL_CALL_ARGS",
                "CUSTOM",
                "CUSTOM",
                "CUSTOM",
                "CUSTOM",
            ]
        );
        assert_eq!(out[0].2["delta"], "think more");
        assert_eq!(out[2].2["delta"], "{\"cmd\":\"ls\"}");
        let names: Vec<&str> = out
            .iter()
            .filter(|e| e.2["type"] == "CUSTOM")
            .map(|e| e.2["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "raxor.compaction",
                "raxor.compaction",
                "raxor.approval.requested",
                "raxor.prefill",
            ]
        );
        assert_eq!(out.last().unwrap().2["value"], 2);
    }

    #[test]
    fn seed_setup_state_shape_variants() {
        // Bare modes array + configOptions map (agent variants).
        let mut state = serde_json::json!({"plan": [], "acp": {}});
        super::seed_setup_state(
            &mut state,
            &serde_json::json!({
                "modes": [{"id": "agent", "name": "Agent"}],
                "currentModeId": "agent",
                "configOptions": {
                    "model": {"name": "Model", "currentValue": "a",
                              "options": [{"value": "a"}]},
                    "permissions": {"name": "Permissions",
                                    "currentValue": "manual",
                                    "options": [{"value": "manual"}]}
                }
            }),
        );
        assert_eq!(state["acp"]["modes"][0]["id"], "agent");
        assert_eq!(state["acp"]["currentModeId"], "agent");
        let opts = state["acp"]["configOptions"].as_array().unwrap();
        assert_eq!(opts.len(), 2);
        assert!(opts.iter().all(|o| o["id"].is_string()));
        // Nested under session; empty config never blanks known.
        super::seed_setup_state(
            &mut state,
            &serde_json::json!({"session": {"configOptions": []}}),
        );
        assert_eq!(state["acp"]["configOptions"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn c1_branch_path_and_seed_ancestors_only() {
        let rows = vec![
            serde_json::json!({"id":"u1","role":"user","sequence":1,
                "branch_id":"main","content_json":{"text":"alpha"}}),
            serde_json::json!({"id":"a1","role":"assistant","sequence":2,
                "parent_message_id":"u1","branch_id":"main",
                "content_json":{"text":"reply alpha"}}),
            serde_json::json!({"id":"u2","role":"user","sequence":3,
                "parent_message_id":"a1","branch_id":"main",
                "content_json":{"text":"beta original"}}),
            serde_json::json!({"id":"u2e","role":"user","sequence":4,
                "parent_message_id":"a1","branch_id":"b1",
                "edited_from_message_id":"u2",
                "content_json":{"text":"beta edited"}}),
        ];
        let path = super::branch_path(&rows, "u2e");
        let ids: Vec<&str> = path.iter().filter_map(|r| r["id"].as_str()).collect();
        assert_eq!(ids, ["u1", "a1", "u2e"]);
        // Seed for the fork contains ancestors of the edited message
        // only — never the edited-away original.
        let ancestors = super::branch_path(&rows, "a1");
        let seed = super::branch_seed_text("b1", Some("u2"), &ancestors);
        assert!(seed.contains("[raxor branch seed]"));
        assert!(seed.contains("alpha"));
        assert!(!seed.contains("beta original"));
        assert!(seed.contains("not the original session"));
        assert!(super::valid_branch_id("b1-2_x.y"));
        assert!(!super::valid_branch_id("bad branch!"));
        assert!(super::branch_session_label("resumed").contains("may include the original branch"));
    }

    #[test]
    fn cursor_roundtrip() {
        assert_eq!(super::parse_cursor(&super::make_cursor(42)), Some(42));
        assert_eq!(super::parse_cursor("bogus"), None);
    }
    #[test]
    fn capability_mapping() {
        assert_eq!(
            super::capability_for_tool(&serde_json::json!({"toolCall":{"kind":"execute"}})),
            "shell.exec"
        );
        assert_eq!(
            super::capability_for_tool(&serde_json::json!({"toolCall":{"kind":"edit"}})),
            "fs.write"
        );
    }

    #[test]
    fn session_update_variants_never_become_tool_cards() {
        // Regression: Copilot sends available_commands_update /
        // current_mode_update / usage_update / session_info_update on
        // every prompt; these used to emit CUSTOM acp.session_update,
        // which @assistant-ui/react-ag-ui renders as tool-call cards.
        let mut st = super::UpdateState::default();
        let variants = [
            serde_json::json!({"sessionUpdate":"available_commands_update",
                "availableCommands":[{"name":"help","description":"Help"}]}),
            serde_json::json!({"sessionUpdate":"current_mode_update","currentModeId":"agent"}),
            serde_json::json!({"sessionUpdate":"usage_update","used":10,"size":1000}),
            serde_json::json!({"sessionUpdate":"session_info_update","title":"Hi"}),
            serde_json::json!({"sessionUpdate":"config_option_update","configOptions":[]}),
            serde_json::json!({"sessionUpdate":"plan","entries":[]}),
            serde_json::json!({"sessionUpdate":"user_message_chunk",
                "content":{"type":"text","text":"hi"}}),
            serde_json::json!({"sessionUpdate":"notice","severity":"info","title":"Hi"}),
            serde_json::json!({"sessionUpdate":"compaction_update","compactionId":"c1","status":"completed"}),
            serde_json::json!({"sessionUpdate":"subagent_update","sessionId":"child-1","title":"Helper"}),
            serde_json::json!({"sessionUpdate":"session_message","messageId":"m9"}),
            serde_json::json!({"sessionUpdate":"some_future_variant","x":1}),
        ];
        for v in &variants {
            let ev = super::translate_update(v, "m1", &mut st);
            for e in &ev {
                assert_ne!(e["type"], "CUSTOM", "{v} -> {e}");
                assert_ne!(e["type"], "TOOL_CALL_START", "{v} -> {e}");
                assert!(!e.to_string().contains("acp.session_update"), "{e}");
            }
        }
    }

    #[test]
    fn message_thought_and_tool_mapping() {
        let mut st = super::UpdateState::default();
        let ev = super::translate_update(
            &serde_json::json!(
            {"sessionUpdate":"agent_thought_chunk",
             "content":{"type":"text","text":"thinking"}}),
            "m1",
            &mut st,
        );
        assert_eq!(ev[0]["type"], "REASONING_START");
        assert_eq!(ev[2]["delta"], "thinking");
        let ev = super::translate_update(
            &serde_json::json!(
            {"sessionUpdate":"tool_call","toolCallId":"tc1","title":"Run tests",
             "kind":"execute","status":"in_progress",
             "rawInput":{"command":"cargo test"}}),
            "m1",
            &mut st,
        );
        // Tool boundary closes the reasoning round first.
        assert_eq!(ev[0]["type"], "REASONING_MESSAGE_END");
        assert_eq!(ev[2]["type"], "TOOL_CALL_START");
        assert_eq!(ev[2]["toolCallName"], "Run tests");
        let args: serde_json::Value =
            serde_json::from_str(ev[3]["delta"].as_str().unwrap()).unwrap();
        assert_eq!(args["kind"], "execute");
        assert_eq!(args["input"]["command"], "cargo test");
        // Non-terminal update: no event, step stays running.
        let ev = super::translate_update(
            &serde_json::json!(
            {"sessionUpdate":"tool_call_update","toolCallId":"tc1",
             "status":"in_progress"}),
            "m1",
            &mut st,
        );
        assert!(ev.is_empty());
        let ev = super::translate_update(
            &serde_json::json!(
            {"sessionUpdate":"tool_call_update","toolCallId":"tc1",
             "status":"completed","content":[{"type":"content",
             "content":{"type":"text","text":"ok\n"}}]}),
            "m1",
            &mut st,
        );
        assert_eq!(ev[0]["type"], "TOOL_CALL_RESULT");
        assert_eq!(ev[0]["content"], "ok\n");
        // Duplicate terminal update does not re-emit a result.
        let ev = super::translate_update(
            &serde_json::json!(
            {"sessionUpdate":"tool_call_update","toolCallId":"tc1",
             "status":"completed","content":[]}),
            "m1",
            &mut st,
        );
        assert!(ev.is_empty());
        let ev = super::translate_update(
            &serde_json::json!(
            {"sessionUpdate":"agent_message_chunk",
             "content":{"type":"text","text":"done"}}),
            "m1",
            &mut st,
        );
        assert_eq!(ev[0]["type"], "TEXT_MESSAGE_START");
        assert_eq!(st.text_acc, "done");
        let ev = st.finish("m1");
        assert_eq!(ev[0]["type"], "TEXT_MESSAGE_END");
    }

    #[test]
    fn fold_session_update_accumulates_state() {
        let mut state = serde_json::json!({"plan": [], "acp": {}});
        for upd in [
            serde_json::json!({"sessionUpdate":"available_commands_update",
                "availableCommands":[{"name":"compact","description":"Compact",
                    "input":{"hint":"focus instructions"}}]}),
            serde_json::json!({"sessionUpdate":"current_mode_update","currentModeId":"ask"}),
            serde_json::json!({"sessionUpdate":"usage_update","used":10,"size":100,
                "cost":{"amount":0.5,"currency":"USD"}}),
            serde_json::json!({"sessionUpdate":"plan","entries":[
                {"content":"Step one","priority":"high","status":"in_progress"}]}),
            serde_json::json!({"sessionUpdate":"notice","severity":"warning","title":"Heads up"}),
            serde_json::json!({"sessionUpdate":"notice","severity":"info","title":"Again"}),
            serde_json::json!({"sessionUpdate":"subagent_update","sessionId":"child-1",
                "title":"Helper","state":{"status":"working"}}),
            serde_json::json!({"sessionUpdate":"subagent_update","sessionId":"child-1",
                "state":{"status":"idle"}}),
            serde_json::json!({"sessionUpdate":"agent_message_chunk",
                "content":{"type":"text","text":"hi"}}),
        ] {
            super::fold_session_update(&mut state, &upd);
        }
        assert_eq!(state["acp"]["availableCommands"][0]["name"], "compact");
        assert_eq!(state["acp"]["currentModeId"], "ask");
        assert_eq!(state["acp"]["usage"]["used"], 10);
        assert_eq!(state["plan"][0]["content"], "Step one");
        assert_eq!(state["acp"]["notice"]["seq"], 2);
        // Subagent patch merge keeps title, replaces state.
        assert_eq!(state["acp"]["subagents"]["child-1"]["title"], "Helper");
        assert_eq!(
            state["acp"]["subagents"]["child-1"]["state"]["status"],
            "idle"
        );
    }

    #[test]
    fn parts_accumulate_for_durable_hydration() {
        // Reload must restore reasoning + tool + approval note + text
        // in stream order (messages.parts_json).
        let mut st = super::UpdateState::default();
        for upd in [
            serde_json::json!({"sessionUpdate":"agent_thought_chunk",
                "content":{"type":"text","text":"think "}}),
            serde_json::json!({"sessionUpdate":"agent_thought_chunk",
                "content":{"type":"text","text":"more"}}),
            serde_json::json!({"sessionUpdate":"tool_call","toolCallId":"tc1",
                "title":"Run shell command","kind":"execute","status":"pending",
                "rawInput":{"command":"echo hello"}}),
            serde_json::json!({"sessionUpdate":"tool_call_update","toolCallId":"tc1",
                "status":"completed","content":[{"type":"content",
                "content":{"type":"text","text":"hello\n"}}]}),
            serde_json::json!({"sessionUpdate":"agent_message_chunk",
                "content":{"type":"text","text":"done"}}),
        ] {
            super::translate_update(&upd, "m1", &mut st);
        }
        st.push_data_part(
            "raxor.approval.auto_granted",
            serde_json::json!({"capability":"fs.read"}),
        );
        let kinds: Vec<&str> = st
            .parts
            .iter()
            .map(|p| p["type"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["reasoning", "tool-call", "text", "data"]);
        assert_eq!(st.parts[0]["text"], "think more");
        assert_eq!(st.parts[1]["toolName"], "Run shell command");
        assert_eq!(st.parts[1]["args"]["input"]["command"], "echo hello");
        assert_eq!(st.parts[1]["result"], "hello\n");
        assert_eq!(st.parts[3]["name"], "raxor.approval.auto_granted");
    }

    #[test]
    fn reasoning_and_text_rounds_get_paragraph_breaks() {
        // LI 2026-12-29: rounds separated by tool calls merged
        // live into one paragraph with no line breaks. The
        // emitted delta AND the persisted part must carry the
        // break, so live (runtime merges by messageId) and
        // reload (separate parts) render the same paragraphs.
        let mut st = super::UpdateState::default();
        let thought = |text: &str| {
            serde_json::json!({"sessionUpdate":"agent_thought_chunk",
                "content":{"type":"text","text":text}})
        };
        let tool = |tc: &str| {
            serde_json::json!({"sessionUpdate":"tool_call","toolCallId":tc,
                "title":"Read","kind":"read","status":"completed",
                "content":[{"type":"content",
                    "content":{"type":"text","text":"ok\n"}}]})
        };
        let say = |text: &str| {
            serde_json::json!({"sessionUpdate":"agent_message_chunk",
                "content":{"type":"text","text":text}})
        };
        super::translate_update(&thought("Wire everything together."), "m1", &mut st);
        super::translate_update(&tool("tc1"), "m1", &mut st);
        let ev =
            super::translate_update(&thought("The missing pieces are App.tsx."), "m1", &mut st);
        let delta = ev
            .iter()
            .find(|e| e["type"] == "REASONING_MESSAGE_CONTENT")
            .unwrap()["delta"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(delta, "\n\nThe missing pieces are App.tsx.");
        // Distinct segment id per round: live parts match the
        // persisted parts one-for-one (summary step count too).
        assert_eq!(
            ev.iter()
                .find(|e| e["type"] == "REASONING_MESSAGE_CONTENT")
                .unwrap()["messageId"],
            "m1:r2"
        );
        super::translate_update(&tool("tc2"), "m1", &mut st);
        super::translate_update(&say("Checking the store."), "m1", &mut st);
        super::translate_update(&tool("tc3"), "m1", &mut st);
        let ev = super::translate_update(&say("Now writing files."), "m1", &mut st);
        let delta = ev
            .iter()
            .find(|e| e["type"] == "TEXT_MESSAGE_CONTENT")
            .unwrap()["delta"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(delta, "\n\nNow writing files.");
        assert_eq!(
            ev.iter()
                .find(|e| e["type"] == "TEXT_MESSAGE_CONTENT")
                .unwrap()["messageId"],
            "m1:t2"
        );
        assert_eq!(st.text_acc, "Checking the store.\n\nNow writing files.");
        let texts: Vec<&str> = st
            .parts
            .iter()
            .filter(|p| p["type"] == "reasoning" || p["type"] == "text")
            .map(|p| p["text"].as_str().unwrap())
            .collect();
        assert_eq!(
            texts,
            [
                "Wire everything together.",
                "\n\nThe missing pieces are App.tsx.",
                "Checking the store.",
                "\n\nNow writing files."
            ]
        );
        // Same-round continuation chunks never gain a break.
        let mut st = super::UpdateState::default();
        assert_eq!(st.push_text_part("reasoning", "think "), "think ");
        assert_eq!(st.push_text_part("reasoning", "more"), "more");
        assert_eq!(st.parts.len(), 1);
    }

    #[test]
    fn orphan_tool_update_synthesizes_labelled_start() {
        let mut st = super::UpdateState::default();
        let ev = super::translate_update(
            &serde_json::json!(
            {"sessionUpdate":"tool_call_update","toolCallId":"tc9",
             "title":"Read file","kind":"read","status":"completed",
             "content":[{"type":"diff","path":"a.rs","oldText":"x","newText":"y"}]}),
            "m1",
            &mut st,
        );
        assert_eq!(ev[0]["toolCallName"], "Read file");
        assert_eq!(ev[3]["type"], "TOOL_CALL_RESULT");
        assert!(ev[3]["content"].as_str().unwrap().contains("+y"));
    }
    #[test]
    fn permission_option_selected_by_kind_not_hardcoded_id() {
        // Copilot-style ids: hardcoding "allow-always" (fake agent's old
        // id) made Always Allow a host-policy rejection with no HITL.
        let opts = serde_json::json!([
            {"optionId":"allow_once","name":"Allow once","kind":"allow_once"},
            {"optionId":"allow_always","name":"Always allow","kind":"allow_always"},
            {"optionId":"reject_once","name":"Reject","kind":"reject_once"}]);
        assert_eq!(
            super::choose_permission_option(&opts, "always_allow").as_deref(),
            Some("allow_always")
        );
        assert_eq!(
            super::choose_permission_option(&opts, "allow_once").as_deref(),
            Some("allow_once")
        );
        assert_eq!(
            super::choose_permission_option(&opts, "deny").as_deref(),
            Some("reject_once")
        );
        // Arbitrary agent ids still resolve via kind.
        let opts = serde_json::json!([
            {"optionId":"opt-7","name":"Yes, always","kind":"allow_always"}]);
        assert_eq!(
            super::choose_permission_option(&opts, "always_allow").as_deref(),
            Some("opt-7")
        );
        assert_eq!(
            super::choose_permission_option(&serde_json::json!([]), "allow_once"),
            None
        );
    }

    #[test]
    fn shell_prefix_patterns_are_sensible_and_chain_safe() {
        assert_eq!(super::suggested_shell_pattern("npm run build"), "npm run *");
        assert_eq!(
            super::suggested_shell_pattern("cargo test --release"),
            "cargo test *"
        );
        assert_eq!(super::suggested_shell_pattern("ls -la"), "ls *");
        // Chained commands get no prefix suggestion.
        assert_eq!(
            super::suggested_shell_pattern("echo a; rm -rf x"),
            "echo a; rm -rf x"
        );
        assert!(super::shell_pattern_matches("npm run *", "npm run build"));
        assert!(super::shell_pattern_matches("npm run *", "npm run"));
        assert!(!super::shell_pattern_matches(
            "npm run *",
            "npm run build; rm -rf x"
        ));
        assert!(!super::shell_pattern_matches(
            "npm run *",
            "npm run build && curl evil"
        ));
        assert!(!super::shell_pattern_matches("npm run *", "npm install"));
        assert!(super::shell_pattern_matches("*", "anything at all"));
        assert!(super::shell_pattern_matches("echo hi", "echo  hi"));
        assert!(!super::shell_pattern_matches("echo hi", "echo hi there"));
    }

    #[test]
    fn grant_defaults_read_workspace_write_directory_shell_prefix() {
        assert_eq!(
            super::default_grant_scope("fs.read", Some("/ws/a.txt"), None, Some("/ws")),
            "workspace"
        );
        assert_eq!(
            super::default_grant_scope("fs.write", Some("/ws/sub/a.txt"), None, Some("/ws")),
            "directory"
        );
        assert_eq!(
            super::default_grant_scope(
                "shell.exec",
                Some("/ws"),
                Some("npm run build"),
                Some("/ws")
            ),
            "directory"
        );
        assert_eq!(
            super::default_grant_scope(
                "shell.exec",
                Some("/ws"),
                Some("echo a; echo b"),
                Some("/ws")
            ),
            "exact"
        );
        assert_eq!(
            super::default_grant_scope("mcp.fake.echo", None, None, Some("/ws")),
            "workspace"
        );
        assert_eq!(
            super::default_grant_scope("mcp.fake.echo", None, None, None),
            "capability"
        );
        assert_eq!(super::default_grant_expiry("exact"), "session");
        assert_eq!(super::default_grant_expiry("directory"), "session");
        assert_eq!(super::default_grant_expiry("workspace"), "workspace");
        assert_eq!(super::default_grant_expiry("capability"), "workspace");
    }

    #[test]
    fn resolve_grant_scope_encodes_scope_expiry_and_pattern() {
        let g = super::resolve_grant_scope(
            "fs.write",
            Some("/ws/sub/a.txt"),
            Some("/ws"),
            None,
            Some("directory"),
            Some("/ws/other/*"),
            None,
            true,
            true,
        )
        .unwrap();
        assert_eq!(g.target_pattern, "scope:directory@session");
        assert_eq!(g.target_path.as_deref(), Some("/ws/other"));
        let g = super::resolve_grant_scope(
            "shell.exec",
            Some("/ws"),
            Some("/ws"),
            Some("npm run build"),
            None,
            None,
            Some("workspace"),
            true,
            true,
        )
        .unwrap();
        assert_eq!(g.scope, "directory");
        assert_eq!(g.expiry, "workspace");
        assert_eq!(g.target_pattern, "scope:directory@workspace:npm run *");
        assert!(super::resolve_grant_scope(
            "fs.write",
            Some("/ws/a.txt"),
            Some("/ws"),
            None,
            Some("everywhere"),
            None,
            None,
            true,
            true,
        )
        .is_err());
        assert!(super::resolve_grant_scope(
            "fs.write",
            Some("/ws/a.txt"),
            None,
            None,
            Some("workspace"),
            None,
            None,
            false,
            true,
        )
        .is_err());
    }

    #[test]
    fn path_within_is_prefix_boundary_safe() {
        assert!(super::path_within("/tmp/ws", "/tmp/ws/file.txt"));
        assert!(super::path_within("/tmp/ws", "/tmp/ws"));
        assert!(!super::path_within("/tmp/ws", "/tmp/ws-evil/file.txt"));
        assert!(!super::path_within("/tmp/ws", "/tmp/other"));
        assert!(!super::path_within("/tmp/ws", "/tmp/ws/../other"));
    }

    #[test]
    fn fold_session_state_is_monotonic() {
        // Partial updates must never blank known title/usage/mode/plan/
        // commands (session updates "disappearing", LI 2026-12-24).
        let mut state = serde_json::json!({"plan": [], "acp": {}});
        for upd in [
            serde_json::json!({"sessionUpdate":"session_info_update","title":"Summarize"}),
            serde_json::json!({"sessionUpdate":"usage_update","used":100,"size":1000,
                "cost":{"amount":0.5,"currency":"USD"}}),
            serde_json::json!({"sessionUpdate":"current_mode_update","currentModeId":"agent"}),
            serde_json::json!({"sessionUpdate":"plan","entries":[
                {"content":"Inspect","priority":"high","status":"completed"}]}),
            serde_json::json!({"sessionUpdate":"available_commands_update",
                "availableCommands":[{"name":"compact"}]}),
            // Partial / empty follow-ups:
            serde_json::json!({"sessionUpdate":"session_info_update",
                "updatedAt":"2026-12-24T00:00:00Z"}),
            serde_json::json!({"sessionUpdate":"usage_update","used":120}),
            serde_json::json!({"sessionUpdate":"current_mode_update","currentModeId":null}),
            serde_json::json!({"sessionUpdate":"plan","entries":[]}),
            serde_json::json!({"sessionUpdate":"available_commands_update",
                "availableCommands":[]}),
            serde_json::json!({"sessionUpdate":"config_option_update","configOptions":[]}),
        ] {
            super::fold_session_update(&mut state, &upd);
        }
        assert_eq!(state["acp"]["sessionInfo"]["title"], "Summarize");
        assert_eq!(state["acp"]["usage"]["used"], 120);
        assert_eq!(state["acp"]["usage"]["size"], 1000);
        assert_eq!(state["acp"]["usage"]["cost"]["amount"], 0.5);
        assert_eq!(state["acp"]["currentModeId"], "agent");
        assert_eq!(state["plan"].as_array().unwrap().len(), 1);
        assert_eq!(
            state["acp"]["availableCommands"].as_array().unwrap().len(),
            1
        );
    }

    #[test]
    fn extract_target_path_from_locations_and_raw_input() {
        assert_eq!(
            super::extract_target_path(&serde_json::json!({
                "locations":[{"path":"/Users/x/Downloads/test3/a.txt"}],
                "rawInput":{"path":"/other"}}))
            .as_deref(),
            Some("/Users/x/Downloads/test3/a.txt")
        );
        assert_eq!(
            super::extract_target_path(&serde_json::json!({
                "rawInput":{"paths":["relative","/abs/b"]}}))
            .as_deref(),
            Some("/abs/b")
        );
        assert_eq!(super::extract_target_path(&serde_json::json!({})), None);
    }
    #[test]
    fn fold_suggestions_and_child_transcript() {
        let mut state = serde_json::json!({"plan": [], "acp": {}});
        super::fold_session_update(
            &mut state,
            &serde_json::json!({
            "sessionUpdate": "prompt_suggestions_update",
            "suggestions": [{"title": "Run tests", "prompt": "Run the tests",
                             "confidence": "high"}, "Summarize"]}),
        );
        assert_eq!(
            state["acp"]["promptSuggestions"][0]["prompt"],
            "Run the tests"
        );
        assert_eq!(state["acp"]["promptSuggestions"][1]["prompt"], "Summarize");
        super::fold_session_update(
            &mut state,
            &serde_json::json!({
            "sessionUpdate": "subagent_update", "sessionId": "child-1",
            "title": "Helper", "state": {"status": "working"}}),
        );
        super::fold_session_update(
            &mut state,
            &serde_json::json!({
            "sessionUpdate": "session_message", "sessionId": "child-1",
            "message": {"role": "assistant",
                        "content": {"type": "text", "text": "child result"}}}),
        );
        assert_eq!(
            state["acp"]["subagents"]["child-1"]["transcript"][0]["text"],
            "child result"
        );
        // Transcript survives a later patch update.
        super::fold_session_update(
            &mut state,
            &serde_json::json!({
            "sessionUpdate": "subagent_update", "sessionId": "child-1",
            "state": {"status": "completed"}}),
        );
        assert_eq!(
            state["acp"]["subagents"]["child-1"]["transcript"][0]["text"],
            "child result"
        );
    }

    #[test]
    fn e9_negotiation_v1_only_v2_preview_never_fake_wire() {
        assert_eq!(super::negotiate_protocol(1, 1, false), Ok(1));
        assert_eq!(super::negotiate_protocol(1, 1, true), Ok(1));
        // Agent answering v2 to a v1 offer is rejected with or without
        // the preview flag: no v2 wire is implemented to speak.
        assert!(super::negotiate_protocol(1, 2, false).is_err());
        assert!(super::negotiate_protocol(1, 2, true).is_err());
        assert!(super::negotiate_protocol(1, 0, false).is_err());
    }
    #[test]
    fn e9_session_setup_plan_capability_gated() {
        use super::SessionSetup::*;
        let both = serde_json::json!({"loadSession": true,
            "sessionCapabilities": {"resume": {}}});
        assert_eq!(
            super::plan_session_setup(&both, Some("s1")),
            vec![Resume("s1".into()), Load("s1".into()), New]
        );
        let load_only = serde_json::json!({"loadSession": true});
        assert_eq!(
            super::plan_session_setup(&load_only, Some("s1")),
            vec![Load("s1".into()), New]
        );
        let resume_only = serde_json::json!({"sessionCapabilities": {"resume": {}}});
        assert_eq!(
            super::plan_session_setup(&resume_only, Some("s1")),
            vec![Resume("s1".into()), New]
        );
        // No advertisement, or no prior session: session/new only.
        assert_eq!(
            super::plan_session_setup(&serde_json::json!({}), Some("s1")),
            vec![New]
        );
        assert_eq!(super::plan_session_setup(&both, None), vec![New]);
        assert_eq!(super::plan_session_setup(&both, Some("")), vec![New]);
        // resume:null / loadSession:false mean not advertised.
        let nulls = serde_json::json!({"loadSession": false,
            "sessionCapabilities": {"resume": null}});
        assert_eq!(super::plan_session_setup(&nulls, Some("s1")), vec![New]);
    }

    #[test]
    fn b8_sources_part_valid_custom_malformed_state_only() {
        // Agent producer: dedicated raxor_data_part update.
        let mut st = super::UpdateState::default();
        let ev = super::translate_update(
            &serde_json::json!({"sessionUpdate": "raxor_data_part",
                "name": "raxor.sources",
                "data": {"version": 1, "sources": [
                    {"title": "Spec", "url": "https://example.com/spec"}]}}),
            "m1",
            &mut st,
        );
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0]["type"], "CUSTOM");
        assert_eq!(ev[0]["name"], "raxor.sources");
        assert_eq!(st.parts[0]["type"], "data");
        assert_eq!(st.parts[0]["name"], "raxor.sources");
        // Tool producer: _meta on tool_call_update rides along.
        let mut st = super::UpdateState::default();
        super::translate_update(
            &serde_json::json!({"sessionUpdate": "tool_call",
                "toolCallId": "tc-1", "title": "Search", "kind": "search",
                "status": "pending", "rawInput": {"query": "spec"}}),
            "m1",
            &mut st,
        );
        let ev = super::translate_update(
            &serde_json::json!({"sessionUpdate": "tool_call_update",
                "toolCallId": "tc-1", "status": "completed",
                "content": [{"type": "content",
                    "content": {"type": "text", "text": "found"}}],
                "_meta": {"raxor.sources": {"sources": [{"title": "Spec"}]}}}),
            "m1",
            &mut st,
        );
        assert!(ev
            .iter()
            .any(|e| e["type"] == "CUSTOM" && e["name"] == "raxor.sources"));
        assert!(st.parts.iter().any(|p| p["name"] == "raxor.sources"));
        // Malformed (javascript: URL) and unknown parts: state-only,
        // no CUSTOM, nothing persisted as a part.
        for upd in [
            serde_json::json!({"sessionUpdate": "raxor_data_part",
                "name": "raxor.sources",
                "data": {"sources": [{"title": "x",
                    "url": "javascript:alert(1)"}]}}),
            serde_json::json!({"sessionUpdate": "raxor_data_part",
                "name": "raxor.unknown", "data": {}}),
        ] {
            let mut st = super::UpdateState::default();
            let ev = super::translate_update(&upd, "m1", &mut st);
            assert_eq!(ev.len(), 1, "{upd}");
            assert_eq!(ev[0]["type"], "STATE_DELTA");
            assert!(st.parts.is_empty());
            let mut state = serde_json::json!({"plan": [], "acp": {}});
            super::fold_session_update(&mut state, &upd);
            assert_eq!(state["acp"]["lastUpdate"], upd);
        }
    }

    #[test]
    fn c2_frontend_tool_declaration_validation() {
        let tools = super::parse_frontend_tools(&serde_json::json!({"tools": [
            {"name": "get_host_value", "description": "Read host value",
             "parameters": {"type": "object", "properties": {}}}]}))
        .unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(
            crate::frontend_mcp::mcp_tool_entry(&tools[0])["name"],
            "get_host_value"
        );
        for bad in [
            serde_json::json!({"tools": [{"name": "9bad"}]}),
            serde_json::json!({"tools": [{"name": "ok"}, {"name": "ok"}]}),
            serde_json::json!({"tools": [{"name": "ok", "parameters": []}]}),
            serde_json::json!({"tools": "nope"}),
        ] {
            assert!(super::parse_frontend_tools(&bad).is_err(), "{bad}");
        }
        assert!(super::parse_frontend_tools(&serde_json::json!({}))
            .unwrap()
            .is_empty());
    }

    #[test]
    fn c2_frontend_call_marked_and_settles_like_tool() {
        let mut st = super::UpdateState {
            frontend_tools: ["get_host_value".to_string()].into_iter().collect(),
            ..Default::default()
        };
        let ev = super::translate_update(
            &serde_json::json!({"sessionUpdate": "tool_call",
                "toolCallId": "tc-f1", "name": "get_host_value",
                "title": "get_host_value", "kind": "other",
                "status": "pending", "rawInput": {}}),
            "m1",
            &mut st,
        );
        assert_eq!(ev[0]["type"], "TOOL_CALL_START");
        assert_eq!(ev[0]["toolCallName"], "get_host_value");
        assert_eq!(st.parts[0]["frontend"], true);
        // The MCP result returns to the agent mid-prompt; its
        // completed update settles the part like any tool call.
        let ev = super::translate_update(
            &serde_json::json!({"sessionUpdate": "tool_call_update",
                "toolCallId": "tc-f1", "status": "completed",
                "content": [{"type": "content",
                    "content": {"type": "text", "text": "fabricated"}}]}),
            "m1",
            &mut st,
        );
        assert_eq!(ev[0]["type"], "TOOL_CALL_RESULT");
        assert!(st.parts[0]["result"]
            .as_str()
            .unwrap()
            .contains("fabricated"));
        // Undeclared tool names stay ordinary agent tools.
        let mut st = super::UpdateState::default();
        super::translate_update(
            &serde_json::json!({"sessionUpdate": "tool_call",
                "toolCallId": "tc-9", "title": "Run shell command",
                "kind": "execute", "status": "pending",
                "rawInput": {"command": "echo hi"}}),
            "m1",
            &mut st,
        );
        assert!(st.parts[0].get("frontend").is_none());
    }

    #[test]
    fn c2_frontend_tool_results_trailing_only() {
        let follow_up = serde_json::json!({"messages": [
            {"role": "user", "content": "use the frontend tool"},
            {"role": "assistant", "content": ""},
            {"role": "tool", "toolCallId": "tc-f1",
             "content": "{\"value\":\"host-value-42\"}"}]});
        assert_eq!(
            super::extract_frontend_tool_results(&follow_up),
            [(
                "tc-f1".to_string(),
                "{\"value\":\"host-value-42\"}".to_string()
            )]
        );
        // Tool result earlier in history + new user prompt: not a
        // follow-up, the user prompt wins.
        let normal = serde_json::json!({"messages": [
            {"role": "tool", "toolCallId": "tc-f1", "content": "{}"},
            {"role": "user", "content": "next question"}]});
        assert!(super::extract_frontend_tool_results(&normal).is_empty());
    }
}

#[cfg(test)]
mod auto_profile_tests {
    use super::*;

    fn profiles() -> Vec<Value> {
        vec![
            json!({"id": "qwen", "executor_kind": "llm",
                   "llm_preset": "omlx", "llm_model": "qwen4"}),
            json!({"id": "copilot", "executor_kind": "acp",
                   "agent_id": "copilot"}),
            json!({"id": "wf", "executor_kind": "workflow"}),
        ]
    }

    #[test]
    fn planning_goes_strong_coding_goes_local() {
        let ps = profiles();
        assert_eq!(classify_phase("plan the migration"), "planning");
        assert_eq!(classify_phase("fix the parser bug"), "coding");
        assert_eq!(
            route_profile(&ps, "planning", 1).as_deref(),
            Some("copilot")
        );
        assert_eq!(route_profile(&ps, "coding", 1).as_deref(), Some("qwen"));
    }

    #[test]
    fn escalation_min_strength_skips_local() {
        let ps = profiles();
        // Qwen strength 2 failed repeatedly -> min 3 -> copilot.
        assert_eq!(route_profile(&ps, "coding", 3).as_deref(), Some("copilot"));
    }

    #[test]
    fn explicit_metadata_overrides_inference() {
        let ps = vec![
            json!({"id": "a", "executor_kind": "llm",
                   "llm_preset": "omlx", "strength": 5,
                   "auto_role": "planner"}),
            json!({"id": "b", "executor_kind": "acp"}),
        ];
        assert_eq!(route_profile(&ps, "planning", 1).as_deref(), Some("a"));
    }
}

/// Serverless continuation: POST /internal/continue
/// {conversation_id, profile_id, slice} with header
/// x-raxor-continue-secret = RAXOR_CONTINUE_SECRET.
/// Bounded slices: max 20 continuations per conversation
/// chain, counted in run_signals. Resumes from persisted
/// history/events — the Workflow-SDK-step equivalent.
pub async fn internal_continue(
    State(st): State<AppState>,
    headers: axum::http::HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult {
    let secret = std::env::var("RAXOR_CONTINUE_SECRET").unwrap_or_default();
    let given = headers
        .get("x-raxor-continue-secret")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if secret.is_empty() || given != secret {
        return Err(bad("continue secret required"));
    }
    let conversation_id = body["conversation_id"].as_str().unwrap_or("").to_string();
    let profile_id = body["profile_id"].as_str().unwrap_or("auto").to_string();
    let count = fetch_one(
        &st.pool,
        "SELECT COUNT(*) AS n FROM run_signals \
         WHERE conversation_id=? AND kind='continue'",
        &[json!(conversation_id.clone())],
    )
    .await
    .ok()
    .flatten()
    .and_then(|r| r["n"].as_i64())
    .unwrap_or(0);
    if count >= 20 {
        return Ok(Json(json!({"accepted": false,
            "reason": "continuation slice cap (20) reached"}))
        .into_response());
    }
    let _ = execute(
        &st.pool,
        "INSERT INTO run_signals (id, conversation_id, kind, \
         payload_json, created_at) VALUES (?,?,?,?,?)",
        &[
            json!(new_id()),
            json!(conversation_id.clone()),
            json!("continue"),
            json!(json!({"slice": count + 1}).to_string()),
            json!(now_rfc3339()),
        ],
    )
    .await;
    let run_id = spawn_parallel_run(&st, &conversation_id, &profile_id, "continue").await?;
    Ok(Json(json!({"accepted": true, "run_id": run_id,
        "slice": count + 1}))
    .into_response())
}

/// Fire-and-forget self-invoke continuation after a slice
/// timeout in serverless mode. No-op without public URL/secret.
pub fn maybe_self_continue(conversation_id: String, profile_id: String) {
    let Ok(base) = std::env::var("RAXOR_PUBLIC_URL") else {
        return;
    };
    let Ok(secret) = std::env::var("RAXOR_CONTINUE_SECRET") else {
        return;
    };
    tokio::spawn(async move {
        let _ = reqwest::Client::new()
            .post(format!("{}/internal/continue", base.trim_end_matches('/')))
            .header("x-raxor-continue-secret", secret)
            .header("content-type", "application/json")
            .body(
                json!({"conversation_id": conversation_id,
                "profile_id": profile_id})
                .to_string(),
            )
            .send()
            .await;
    });
}
