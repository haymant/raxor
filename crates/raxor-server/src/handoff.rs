//! HITL handoff (docs/HITL-HANDOFF.md): a task packet an owner
//! exports to an external agent (any LLM/chat/CLI outside RAXOR),
//! whose result comes back as JSON (or a markdown fenced block),
//! is validated fail-closed, previewed, and only ingested on
//! explicit owner accept.
//!
//! Storage is one owner-scoped JSON file, `lake_dir/handoffs.json`
//! (`{schema_version, handoffs: [...], audit_events: [...]}`), so
//! the API, the `raxor handoff` CLI, and the
//! `raxor.hitl_handoff` workflow handler share one core with no
//! migration. Writes are lock-file guarded + atomic rename.
//!
//! Tier discipline: an accepted `extract_claims` result enters the
//! token lake at `tier2_llm` with producer kind `human` (the owner
//! accepting is the review) and `tier_raise_by` naming the
//! external agent provenance — the external agent alone never
//! raises tier (token_lake tier_guard).

use crate::auth::AuthIdentity;
use crate::db::fetch_all;
use crate::routes::{err, ApiError, ApiResult};
use crate::token_lake::{put_token, PutRequest};
use crate::workflows::{append_event_standalone, is_cancel_requested, owner, Claim};
use crate::AppState;
use axum::{
    extract::{Extension, Path, Query, State},
    http::{header, StatusCode},
    response::IntoResponse,
    Json,
};
use raxor_core::{new_id, now_rfc3339, rfc3339_from_unix, unix_now};
use raxor_workflow::template::{canonical_json, sha256_hex, HandlerFailure};
use raxor_workflow::token_lake::{is_rfc3339_like, normalize_ts, Producer};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path as FsPath, PathBuf};
use std::time::{Duration, Instant};

pub const HANDOFF_SCHEMA_VERSION: u32 = 1;
pub const KINDS: &[&str] = &["extract_claims", "review", "commentary", "custom"];
pub const STATUSES: &[&str] = &["pending", "submitted", "accepted", "rejected", "expired"];
/// Default packet lifetime when neither `expires_at` nor
/// `ttl_secs` is given.
pub const DEFAULT_TTL_SECS: i64 = 7 * 86_400;
/// Default workflow-handler wait (args.timeout_secs).
pub const DEFAULT_TIMEOUT_SECS: u64 = 86_400;

#[derive(Debug, Clone)]
pub struct FieldError {
    pub path: String,
    pub message: String,
}

impl FieldError {
    fn new(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            message: message.into(),
        }
    }
    fn to_json(&self) -> Value {
        json!({"path": self.path, "message": self.message})
    }
}

/// Core error: either an HTTP-shaped error or line-level
/// validation errors (`[{path, message}]`, fail closed).
#[derive(Debug)]
pub enum HandoffError {
    Api(ApiError),
    Validation(Vec<FieldError>),
}

impl HandoffError {
    pub fn message(&self) -> String {
        match self {
            HandoffError::Api(e) => e.1.clone(),
            HandoffError::Validation(errors) => errors
                .iter()
                .map(|e| format!("{}: {}", e.path, e.message))
                .collect::<Vec<_>>()
                .join("; "),
        }
    }
    fn into_response(self) -> axum::response::Response {
        match self {
            HandoffError::Api(e) => e.into_response(),
            HandoffError::Validation(errors) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({
                    "error": format!(
                        "handoff validation failed: {}",
                        errors
                            .iter()
                            .take(3)
                            .map(|e| format!("{}: {}", e.path, e.message))
                            .collect::<Vec<_>>()
                            .join("; ")
                    ),
                    "errors": errors.iter().map(FieldError::to_json).collect::<Vec<_>>(),
                })),
            )
                .into_response(),
        }
    }
}

impl From<ApiError> for HandoffError {
    fn from(e: ApiError) -> Self {
        HandoffError::Api(e)
    }
}

type HResult<T> = Result<T, HandoffError>;

fn bad(message: impl Into<String>) -> HandoffError {
    err(StatusCode::BAD_REQUEST, message).into()
}
fn conflict(message: impl Into<String>) -> HandoffError {
    err(StatusCode::CONFLICT, message).into()
}
fn not_found() -> HandoffError {
    err(StatusCode::NOT_FOUND, "handoff not found").into()
}

// ---------- storage ----------

pub fn store_path(lake_dir: &FsPath) -> PathBuf {
    lake_dir.join("handoffs.json")
}

fn empty_store() -> Value {
    json!({
        "schema_version": HANDOFF_SCHEMA_VERSION,
        "handoffs": [],
        "audit_events": [],
    })
}

/// Read the store. Missing file = empty store; corrupt file is a
/// hard error (never silently reset owner data).
pub fn load_store(lake_dir: &FsPath) -> HResult<Value> {
    let path = store_path(lake_dir);
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(empty_store()),
        Err(e) => {
            return Err(err(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("read {}: {e}", path.display()),
            )
            .into())
        }
    };
    if raw.trim().is_empty() {
        return Ok(empty_store());
    }
    let store: Value = serde_json::from_str(&raw).map_err(|e| {
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "{} is corrupt JSON ({e}); refusing to overwrite it",
                path.display()
            ),
        )
    })?;
    if !store["handoffs"].is_array() {
        return Err(err(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "{} has no handoffs array; refusing to overwrite it",
                path.display()
            ),
        )
        .into());
    }
    Ok(store)
}

fn save_store(lake_dir: &FsPath, store: &Value) -> HResult<()> {
    std::fs::create_dir_all(lake_dir).map_err(|e| {
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("create {}: {e}", lake_dir.display()),
        )
    })?;
    let path = store_path(lake_dir);
    // Unique tmp per process+call so concurrent writers that both
    // passed the lock (stale-steal) still rename atomically.
    let tmp = lake_dir.join(format!(
        ".handoffs.json.tmp-{}-{}",
        std::process::id(),
        new_id()
    ));
    let body = serde_json::to_string_pretty(store).unwrap_or_default();
    std::fs::write(&tmp, body).map_err(|e| {
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("write {}: {e}", tmp.display()),
        )
    })?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("rename {} -> {}: {e}", tmp.display(), path.display()),
        )
    })?;
    Ok(())
}

/// Advisory lock file around load-modify-save so the server, CLI,
/// and workflow handler cannot clobber each other. A lock older
/// than 10s is treated as stale (crashed holder) and stolen.
struct StoreLock {
    path: PathBuf,
}

impl StoreLock {
    fn acquire(lake_dir: &FsPath) -> HResult<Self> {
        let _ = std::fs::create_dir_all(lake_dir);
        let path = lake_dir.join(".handoffs.json.lock");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(_) => return Ok(Self { path }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let stale = std::fs::metadata(&path)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.elapsed().ok())
                        .is_some_and(|age| age > Duration::from_secs(10));
                    if stale {
                        let _ = std::fs::remove_file(&path);
                        continue;
                    }
                    if Instant::now() >= deadline {
                        return Err(err(
                            StatusCode::SERVICE_UNAVAILABLE,
                            "handoffs.json is locked by another writer; retry shortly",
                        )
                        .into());
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => {
                    return Err(err(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("lock {}: {e}", path.display()),
                    )
                    .into())
                }
            }
        }
    }
}

impl Drop for StoreLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Locked load-modify-save. The closure mutates the store; on
/// error nothing is saved.
fn mutate_store<T>(lake_dir: &FsPath, f: impl FnOnce(&mut Value) -> HResult<T>) -> HResult<T> {
    let _lock = StoreLock::acquire(lake_dir)?;
    let mut store = load_store(lake_dir)?;
    let out = f(&mut store)?;
    save_store(lake_dir, &store)?;
    Ok(out)
}

fn audit(store: &mut Value, owner_id: &str, handoff_id: &str, event: &str, detail: Value) {
    if !store["audit_events"].is_array() {
        store["audit_events"] = json!([]);
    }
    store["audit_events"].as_array_mut().unwrap().push(json!({
        "id": new_id(),
        "handoff_id": handoff_id,
        "owner_id": owner_id,
        "event": event,
        "at": now_rfc3339(),
        "detail": detail,
    }));
}

fn records_mut(store: &mut Value) -> &mut Vec<Value> {
    if !store["handoffs"].is_array() {
        store["handoffs"] = json!([]);
    }
    store["handoffs"].as_array_mut().unwrap()
}

/// Lazy expiry: pending/submitted past expires_at -> expired
/// (+ audit). Returns true when a record changed.
fn expire_sweep(store: &mut Value) -> bool {
    let now = now_rfc3339();
    let mut changed = Vec::new();
    for rec in records_mut(store).iter_mut() {
        let status = rec["status"].as_str().unwrap_or("");
        let expires = rec["expires_at"].as_str().unwrap_or("");
        if matches!(status, "pending" | "submitted")
            && !expires.is_empty()
            && expires <= now.as_str()
        {
            rec["status"] = json!("expired");
            rec["updated_at"] = json!(now.clone());
            changed.push((
                rec["owner_id"].as_str().unwrap_or_default().to_string(),
                rec["id"].as_str().unwrap_or_default().to_string(),
            ));
        }
    }
    for (owner_id, id) in &changed {
        audit(store, owner_id, id, "expired", json!({}));
    }
    !changed.is_empty()
}

/// Read path with expiry applied (persisted only when a record
/// actually expired, so polling does not rewrite the file).
fn load_fresh(lake_dir: &FsPath) -> HResult<Value> {
    let mut store = load_store(lake_dir)?;
    // Cheap pre-check on the in-memory copy; only take the lock
    // when something would change.
    let mut probe = store.clone();
    if expire_sweep(&mut probe) {
        store = mutate_store(lake_dir, |s| {
            expire_sweep(s);
            Ok(s.clone())
        })?;
    }
    Ok(store)
}

fn find_record<'a>(store: &'a Value, owner_id: &str, id: &str) -> Option<&'a Value> {
    store["handoffs"]
        .as_array()?
        .iter()
        .find(|r| r["owner_id"].as_str() == Some(owner_id) && r["id"].as_str() == Some(id))
}

fn find_record_mut<'a>(store: &'a mut Value, owner_id: &str, id: &str) -> Option<&'a mut Value> {
    records_mut(store)
        .iter_mut()
        .find(|r| r["owner_id"].as_str() == Some(owner_id) && r["id"].as_str() == Some(id))
}

// ---------- packet defaults (incl. NIP preset) ----------

fn default_instructions(kind: &str) -> &'static str {
    match kind {
        "extract_claims" => {
            "Extract factual claims from the input transcript/content. \
             For each claim give: text (your paraphrase), entity (the \
             company/person/topic the claim is about), and quote — an \
             EXACT verbatim substring of the input content or one \
             chunk, copied character for character. Never invent or \
             paraphrase a quote; if you cannot quote it exactly, omit \
             the claim. Optionally add entity_kind, direction, \
             horizon, confidence (0..1), and span {chunk_id, start, end}."
        }
        "review" => {
            "Review the input and return a decision: approve, reject, \
             or request_changes, with a short summary and findings \
             (each with severity info|warning|error and message)."
        }
        "commentary" => {
            "Write commentary on the input. Return the commentary \
             text, an optional title, and optional citations."
        }
        _ => "Complete the task described by the input and return a JSON object matching output_schema.",
    }
}

fn default_output_schema(kind: &str) -> Value {
    match kind {
        "extract_claims" => json!({
            "type": "object",
            "required": ["claims"],
            "properties": {
                "task_id": {"type": "string"},
                "idempotency_key": {"type": "string"},
                "claims": {"type": "array", "items": {
                    "type": "object",
                    "required": ["text", "entity", "quote"],
                    "properties": {
                        "text": {"type": "string"},
                        "entity": {"type": "string"},
                        "entity_kind": {"type": "string", "enum": ["company", "person", "topic", "other"]},
                        "quote": {"type": "string"},
                        "span": {"type": ["object", "array"]},
                        "direction": {"type": "string", "enum": ["positive", "negative", "neutral", "mixed"]},
                        "horizon": {"type": "string"},
                        "confidence": {"type": "number"},
                        "known_at": {"type": "string"},
                        "ticker": {"type": "string"},
                        "aliases": {"type": "array", "items": {"type": "string"}}
                    }
                }},
                "entities": {"type": "array", "items": {
                    "type": "object",
                    "properties": {
                        "name": {"type": "string"},
                        "canonical_name": {"type": "string"},
                        "kind": {"type": "string", "enum": ["company", "person", "topic", "other"]},
                        "aliases": {"type": "array", "items": {"type": "string"}},
                        "ticker": {"type": "string"}
                    }
                }}
            }
        }),
        "review" => json!({
            "type": "object",
            "required": ["decision", "summary"],
            "properties": {
                "task_id": {"type": "string"},
                "idempotency_key": {"type": "string"},
                "decision": {"type": "string", "enum": ["approve", "reject", "request_changes"]},
                "summary": {"type": "string"},
                "findings": {"type": "array", "items": {
                    "type": "object",
                    "required": ["message"],
                    "properties": {
                        "severity": {"type": "string", "enum": ["info", "warning", "error"]},
                        "message": {"type": "string"}
                    }
                }}
            }
        }),
        "commentary" => json!({
            "type": "object",
            "required": ["commentary"],
            "properties": {
                "task_id": {"type": "string"},
                "idempotency_key": {"type": "string"},
                "title": {"type": "string"},
                "commentary": {"type": "string"},
                "citations": {"type": "array"}
            }
        }),
        _ => json!({"type": "object"}),
    }
}

fn default_example(kind: &str) -> Value {
    match kind {
        "extract_claims" => json!({
            "claims": [{
                "text": "Acme raised full-year guidance.",
                "entity": "Acme Corp",
                "entity_kind": "company",
                "quote": "we are raising our full-year guidance",
                "direction": "positive",
                "confidence": 0.9
            }],
            "entities": [{"name": "Acme Corp", "kind": "company", "aliases": ["Acme"]}]
        }),
        "review" => json!({
            "decision": "request_changes",
            "summary": "One blocking issue found.",
            "findings": [{"severity": "error", "message": "Quote does not match the source."}]
        }),
        "commentary" => json!({
            "title": "Guidance raise",
            "commentary": "Acme's guidance raise signals...",
            "citations": []
        }),
        _ => json!({}),
    }
}

/// Split a transcript into chunks on blank lines (paragraphs);
/// long paragraphs are hard-split so no chunk is unbounded.
/// Chunk ids are stable: chunk-1, chunk-2, ...
pub fn chunk_transcript(transcript: &str) -> Vec<Value> {
    const MAX_CHARS: usize = 4000;
    let mut chunks = Vec::new();
    for para in transcript.split("\n\n") {
        let para = para.trim();
        if para.is_empty() {
            continue;
        }
        let mut rest = para;
        while rest.chars().count() > MAX_CHARS {
            let cut = rest
                .char_indices()
                .nth(MAX_CHARS)
                .map(|(i, _)| i)
                .unwrap_or(rest.len());
            // Prefer a sentence/space boundary near the cap.
            let boundary = rest[..cut]
                .rfind(['.', ' ', '\n'])
                .map(|i| i + 1)
                .filter(|i| *i > MAX_CHARS / 2)
                .unwrap_or(cut);
            let (head, tail) = rest.split_at(boundary);
            chunks.push(head.trim().to_string());
            rest = tail.trim_start();
        }
        if !rest.is_empty() {
            chunks.push(rest.to_string());
        }
    }
    if chunks.is_empty() && !transcript.trim().is_empty() {
        chunks.push(transcript.trim().to_string());
    }
    chunks
        .into_iter()
        .enumerate()
        .map(|(i, text)| json!({"id": format!("chunk-{}", i + 1), "text": text}))
        .collect()
}

// ---------- create ----------

fn str_field<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
    body.get(key)
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
}

/// Normalise a create body into packet parts. Accepts the packet
/// shape plus shorthands: top-level content/refs/chunks, and the
/// NIP preset (`preset: "nip_extract_claims"` or kind
/// extract_claims with `transcript` / `transcript_chunks`), which
/// auto-fills instructions/schema/example and chunks the
/// transcript.
fn normalize_create(body: &Value) -> HResult<Value> {
    let preset = str_field(body, "preset");
    // Kind aliases accepted from UI/CLI shorthand; the packet
    // always carries the canonical kind.
    let kind_alias = |k: &str| -> String {
        match k {
            "generic" | "code" => "custom".into(),
            "nip_extract" | "extract" => "extract_claims".into(),
            "summarize" | "summary" => "commentary".into(),
            other => other.to_string(),
        }
    };
    let kind = match (str_field(body, "kind"), preset) {
        (Some(k), _) => kind_alias(k),
        (None, Some("nip_extract_claims" | "extract_claims")) => "extract_claims".into(),
        (None, Some(other)) => return Err(bad(format!("unknown preset {other:?}"))),
        (None, None) => {
            return Err(bad(
                "kind is required (extract_claims|review|commentary|custom)",
            ))
        }
    };
    if !KINDS.contains(&kind.as_str()) {
        return Err(bad(format!(
            "kind must be one of {}, got {kind:?}",
            KINDS.join("|")
        )));
    }
    let input_in = body.get("input").cloned().unwrap_or_else(|| json!({}));
    if !input_in.is_object() {
        return Err(bad("input must be an object {refs, content, chunks}"));
    }
    let mut refs = input_in
        .get("refs")
        .cloned()
        .or_else(|| body.get("refs").cloned())
        .or_else(|| body.get("input_refs").cloned())
        .unwrap_or_else(|| json!([]));
    if refs.is_string() {
        refs = json!([refs]);
    }
    if !refs.is_array() {
        return Err(bad("input.refs must be an array"));
    }
    let mut content = input_in
        .get("content")
        .and_then(|v| v.as_str())
        .or_else(|| str_field(body, "content"))
        .or_else(|| str_field(body, "input_content"))
        .map(str::to_string);
    // extract_claims with bare content (UI transcript paste):
    // chunk it like the NIP preset so span.chunk_id works.
    let mut preset_chunks: Option<Value> = None;
    if kind == "extract_claims" {
        if let Some(text) = content.clone() {
            preset_chunks = Some(Value::Array(chunk_transcript(&text)));
        }
    }
    let mut chunks = input_in
        .get("chunks")
        .cloned()
        .or_else(|| body.get("chunks").cloned())
        .or_else(|| body.get("transcript_chunks").cloned())
        .or(preset_chunks);
    // Transcript shorthand (NIP preset): chunk it; keep the full
    // text as content too so quotes verify against either.
    if let Some(transcript) = str_field(body, "transcript")
        .or_else(|| input_in.get("transcript").and_then(|v| v.as_str()))
    {
        if chunks.is_none() {
            chunks = Some(Value::Array(chunk_transcript(transcript)));
        }
        if content.is_none() {
            content = Some(transcript.to_string());
        }
        if refs.as_array().is_some_and(|r| r.is_empty()) {
            if let Some(source) =
                str_field(body, "source_ref").or_else(|| str_field(body, "source"))
            {
                refs = json!([source]);
            }
        }
    }
    if let Some(c) = &chunks {
        if !c.is_array() {
            return Err(bad(
                "input.chunks must be an array of strings or {id, text} objects",
            ));
        }
        for (i, chunk) in c.as_array().unwrap().iter().enumerate() {
            let ok = chunk.as_str().is_some_and(|s| !s.trim().is_empty())
                || chunk["text"].as_str().is_some_and(|s| !s.trim().is_empty());
            if !ok {
                return Err(bad(format!(
                    "input.chunks[{i}] must be a non-empty string or {{id, text}} object"
                )));
            }
        }
        if c.as_array().unwrap().is_empty() {
            chunks = None;
        }
    }
    let has_text = content.as_deref().is_some_and(|s| !s.trim().is_empty()) || chunks.is_some();
    if !has_text && refs.as_array().is_some_and(|r| r.is_empty()) {
        return Err(bad(
            "input needs content, chunks, transcript, or at least one ref",
        ));
    }
    if kind == "extract_claims" && !has_text {
        return Err(bad(
            "extract_claims needs input content/chunks (quotes are verified verbatim against it)",
        ));
    }
    let mut input = json!({"refs": refs});
    if let Some(content) = content {
        input["content"] = json!(content);
    }
    if let Some(chunks) = chunks {
        input["chunks"] = chunks;
    }
    let instructions = str_field(body, "instructions")
        .map(str::to_string)
        .unwrap_or_else(|| default_instructions(&kind).to_string());
    let output_schema = body
        .get("output_schema")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(|| default_output_schema(&kind));
    let example = body
        .get("example")
        .filter(|v| !v.is_null())
        .cloned()
        .unwrap_or_else(|| default_example(&kind));
    Ok(json!({
        "kind": kind,
        "instructions": instructions,
        "input": input,
        "output_schema": output_schema,
        "example": example,
    }))
}

fn expiry_from_body(body: &Value) -> HResult<Option<String>> {
    if let Some(expires) = str_field(body, "expires_at") {
        if !is_rfc3339_like(expires) {
            return Err(bad(format!("expires_at must be RFC3339, got {expires:?}")));
        }
        return Ok(Some(normalize_ts(expires)));
    }
    match body.get("ttl_secs") {
        None | Some(Value::Null) => Ok(Some(rfc3339_from_unix(unix_now() + DEFAULT_TTL_SECS))),
        Some(v) => {
            let ttl = v
                .as_i64()
                .ok_or_else(|| bad("ttl_secs must be an integer number of seconds"))?;
            if ttl < 0 {
                return Err(bad("ttl_secs must be >= 0 (0 = never expires)"));
            }
            if ttl == 0 {
                Ok(None)
            } else {
                Ok(Some(rfc3339_from_unix(unix_now() + ttl)))
            }
        }
    }
}

/// Create (or idempotently find) a handoff. `origin` is recorded
/// verbatim, e.g. {"type":"api"} / {"type":"cli"} /
/// {"type":"workflow","run_id":...,"transition":...}.
/// Returns (record, created).
pub fn create_handoff(
    lake_dir: &FsPath,
    owner_id: &str,
    body: &Value,
    origin: Value,
) -> HResult<(Value, bool)> {
    let parts = normalize_create(body)?;
    let kind = parts["kind"].as_str().unwrap().to_string();
    let input = parts["input"].clone();
    let input_hash = sha256_hex(canonical_json(&input).as_bytes());
    let idempotency_key = str_field(body, "idempotency_key")
        .map(str::to_string)
        .unwrap_or_else(|| format!("handoff-{}", new_id()));
    let expires_at = expiry_from_body(body)?;
    mutate_store(lake_dir, |store| {
        expire_sweep(store);
        if let Some(existing) = records_mut(store).iter().find(|r| {
            r["owner_id"].as_str() == Some(owner_id)
                && r["idempotency_key"].as_str() == Some(idempotency_key.as_str())
        }) {
            // Same key + same task = replay; same key + different
            // task = caller bug, fail closed.
            let same = existing["kind"].as_str() == Some(kind.as_str())
                && existing["input_hash"].as_str() == Some(input_hash.as_str())
                && existing["packet"]["instructions"] == parts["instructions"];
            if !same {
                return Err(conflict(format!(
                    "idempotency_key {idempotency_key:?} already used for a different handoff task"
                )));
            }
            return Ok((existing.clone(), false));
        }
        let id = new_id();
        let created_at = now_rfc3339();
        let mut packet = json!({
            "schema_version": HANDOFF_SCHEMA_VERSION,
            "task_id": id,
            "kind": kind,
            "instructions": parts["instructions"],
            "input": input,
            "input_hash": input_hash,
            "output_schema": parts["output_schema"],
            "example": parts["example"],
            "provenance_required": true,
            "idempotency_key": idempotency_key,
            "created_at": created_at,
            "expires_at": expires_at,
            "status": "pending",
        });
        // packet_hash covers the packet minus mutable status.
        let mut hash_input = packet.clone();
        hash_input.as_object_mut().unwrap().remove("status");
        let packet_hash = sha256_hex(canonical_json(&hash_input).as_bytes());
        packet["packet_hash"] = json!(packet_hash);
        let record = json!({
            "id": id,
            "task_id": id,
            "owner_id": owner_id,
            "schema_version": HANDOFF_SCHEMA_VERSION,
            "kind": kind,
            "status": "pending",
            "packet": packet,
            "packet_hash": packet_hash,
            "input_hash": input_hash,
            "idempotency_key": idempotency_key,
            "origin": origin,
            "created_at": created_at,
            "expires_at": expires_at,
            "updated_at": created_at,
            "result": Value::Null,
            "accepted": Value::Null,
            "rejection": Value::Null,
        });
        records_mut(store).push(record.clone());
        audit(
            store,
            owner_id,
            &id,
            "created",
            json!({"kind": kind, "packet_hash": packet_hash, "origin": record["origin"]}),
        );
        Ok((record, true))
    })
}

// ---------- views / export ----------

fn packet_view(record: &Value) -> Value {
    let mut packet = record["packet"].clone();
    packet["status"] = record["status"].clone();
    packet
}

pub fn summary_view(record: &Value) -> Value {
    json!({
        "id": record["id"],
        "task_id": record["task_id"],
        "kind": record["kind"],
        "status": record["status"],
        "instructions": record["packet"]["instructions"],
        "input_refs": record["packet"]["input"]["refs"],
        "input_hash": record["input_hash"],
        "packet_hash": record["packet_hash"],
        "idempotency_key": record["idempotency_key"],
        "origin": record["origin"],
        "created_at": record["created_at"],
        "expires_at": record["expires_at"],
        "updated_at": record["updated_at"],
        "provenance": record["result"]["provenance"],
        "preview": record["result"]["preview"],
        "result_hash": record["result"]["result_hash"],
        "token_ids": record["accepted"]["token_ids"],
    })
}

pub fn detail_view(store: &Value, record: &Value) -> Value {
    let audit_events: Vec<Value> = store["audit_events"]
        .as_array()
        .map(|events| {
            events
                .iter()
                .filter(|e| e["handoff_id"] == record["id"] && e["owner_id"] == record["owner_id"])
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let mut view = summary_view(record);
    view["packet"] = packet_view(record);
    view["result"] = record["result"].clone();
    // UI convenience: a stored result is by construction valid
    // (invalid submissions are refused, never stored).
    view["validation"] = if record["result"].is_object() {
        json!({"valid": true, "counts": record["result"]["preview"], "errors": []})
    } else {
        Value::Null
    };
    view["accepted"] = record["accepted"].clone();
    view["rejection"] = record["rejection"].clone();
    view["audit_events"] = json!(audit_events);
    view
}

pub fn get_handoff(lake_dir: &FsPath, owner_id: &str, id: &str) -> HResult<Value> {
    let store = load_fresh(lake_dir)?;
    let record = find_record(&store, owner_id, id).ok_or_else(not_found)?;
    Ok(detail_view(&store, record))
}

pub fn list_handoffs(
    lake_dir: &FsPath,
    owner_id: &str,
    status: Option<&str>,
    kind: Option<&str>,
    limit: usize,
) -> HResult<Vec<Value>> {
    let store = load_fresh(lake_dir)?;
    let mut items: Vec<Value> = store["handoffs"]
        .as_array()
        .map(|records| {
            records
                .iter()
                .filter(|r| r["owner_id"].as_str() == Some(owner_id))
                .filter(|r| status.is_none_or(|s| r["status"].as_str() == Some(s)))
                .filter(|r| kind.is_none_or(|k| r["kind"].as_str() == Some(k)))
                .map(summary_view)
                .collect()
        })
        .unwrap_or_default();
    items.reverse(); // newest first (append order)
    items.truncate(limit.clamp(1, 1000));
    Ok(items)
}

fn chunk_texts(input: &Value) -> Vec<(Option<String>, String)> {
    input["chunks"]
        .as_array()
        .map(|chunks| {
            chunks
                .iter()
                .filter_map(|c| {
                    if let Some(s) = c.as_str() {
                        Some((None, s.to_string()))
                    } else {
                        Some((
                            c["id"].as_str().map(str::to_string),
                            c["text"].as_str()?.to_string(),
                        ))
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Markdown packet for pasting into an external agent.
pub fn export_markdown(record: &Value) -> String {
    let packet = packet_view(record);
    let mut out = String::new();
    out.push_str(&format!(
        "# RAXOR handoff task {}\n\n",
        packet["task_id"].as_str().unwrap_or("")
    ));
    out.push_str(&format!(
        "- kind: `{}`\n- status: `{}`\n- idempotency_key: `{}`\n- input_hash: `{}`\n- packet_hash: `{}`\n- created_at: {}\n- expires_at: {}\n\n",
        packet["kind"].as_str().unwrap_or(""),
        packet["status"].as_str().unwrap_or(""),
        packet["idempotency_key"].as_str().unwrap_or(""),
        packet["input_hash"].as_str().unwrap_or(""),
        packet["packet_hash"].as_str().unwrap_or(""),
        packet["created_at"].as_str().unwrap_or(""),
        packet["expires_at"].as_str().unwrap_or("never"),
    ));
    out.push_str("## Instructions\n\n");
    out.push_str(packet["instructions"].as_str().unwrap_or(""));
    out.push_str("\n\n## Input\n\n");
    if let Some(refs) = packet["input"]["refs"].as_array() {
        if !refs.is_empty() {
            out.push_str("Refs:\n");
            for r in refs {
                out.push_str(&format!(
                    "- {}\n",
                    r.as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| r.to_string())
                ));
            }
            out.push('\n');
        }
    }
    let chunks = chunk_texts(&packet["input"]);
    if !chunks.is_empty() {
        for (i, (id, text)) in chunks.iter().enumerate() {
            out.push_str(&format!(
                "### {}\n\n{}\n\n",
                id.clone().unwrap_or_else(|| format!("chunk-{}", i + 1)),
                text
            ));
        }
    } else if let Some(content) = packet["input"]["content"].as_str() {
        out.push_str(content);
        out.push_str("\n\n");
    }
    out.push_str("## Output schema\n\n```json\n");
    out.push_str(&serde_json::to_string_pretty(&packet["output_schema"]).unwrap_or_default());
    out.push_str("\n```\n\n## Example result\n\n```json\n");
    out.push_str(&serde_json::to_string_pretty(&packet["example"]).unwrap_or_default());
    out.push_str("\n```\n\n## How to reply\n\n");
    out.push_str(&format!(
        "Reply with ONE JSON object (a ```json fenced block is fine) matching the output schema. \
         Include `\"task_id\": \"{}\"` and `\"idempotency_key\": \"{}\"` exactly as above, and provenance \
         identifying you: `\"provenance\": {{\"agent\": \"<your name>\", \"model\": \"<model>\", \"date\": \"<RFC3339 date>\"}}` \
         (or supply provenance alongside the result when importing).",
        packet["task_id"].as_str().unwrap_or(""),
        packet["idempotency_key"].as_str().unwrap_or(""),
    ));
    if packet["kind"] == "extract_claims" {
        out.push_str(
            " Every claim `quote` must be an exact verbatim substring of the input above; \
             paraphrased quotes are rejected.",
        );
    }
    out.push('\n');
    out
}

pub fn export_packet(
    lake_dir: &FsPath,
    owner_id: &str,
    id: &str,
    format: &str,
) -> HResult<(String, &'static str)> {
    let store = load_fresh(lake_dir)?;
    let record = find_record(&store, owner_id, id).ok_or_else(not_found)?;
    match format {
        "md" | "markdown" => Ok((export_markdown(record), "text/markdown; charset=utf-8")),
        "json" => Ok((
            serde_json::to_string_pretty(&packet_view(record)).unwrap_or_default(),
            "application/json",
        )),
        other => Err(bad(format!("format must be md or json, got {other:?}"))),
    }
}

// ---------- result parsing + validation (pure) ----------

/// Parse a result payload: a JSON value, or text that is JSON or
/// contains a markdown fenced block (```json ... ``` preferred).
/// Plain text is wrapped for commentary/custom only.
pub fn parse_result_text(kind: &str, text: &str) -> Result<Value, Vec<FieldError>> {
    let trimmed = text.trim();
    // Fenced block anywhere in the reply (agents add prose).
    let mut fenced: Option<&str> = None;
    let mut rest = trimmed;
    while let Some(start) = rest.find("```") {
        let after = &rest[start + 3..];
        let Some(nl) = after.find('\n') else { break };
        let lang = after[..nl].trim();
        let body = &after[nl + 1..];
        let Some(end) = body.find("```") else { break };
        if lang.is_empty() || lang.eq_ignore_ascii_case("json") {
            fenced = Some(body[..end].trim());
            if lang.eq_ignore_ascii_case("json") {
                break;
            }
        }
        rest = &body[end + 3..];
    }
    let candidate = fenced.unwrap_or(trimmed);
    match serde_json::from_str::<Value>(candidate) {
        Ok(v) => Ok(v),
        Err(e) => match kind {
            "commentary" if fenced.is_none() && !trimmed.is_empty() => {
                Ok(json!({"commentary": trimmed}))
            }
            "custom" if fenced.is_none() && !trimmed.is_empty() => Ok(json!({"text": trimmed})),
            _ => Err(vec![FieldError::new(
                "$",
                format!("result is not valid JSON (or a ```json fenced block): {e}"),
            )]),
        },
    }
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn type_ok(want: &str, got: &Value) -> bool {
    match want {
        "string" => got.is_string(),
        "number" => got.is_number(),
        "integer" => got.is_i64() || got.is_u64(),
        "boolean" => got.is_boolean(),
        "object" => got.is_object(),
        "array" => got.is_array(),
        "null" => got.is_null(),
        _ => true,
    }
}

/// JSON-Schema subset validator (type/required/properties/items/
/// enum/additionalProperties:false), collecting every error with
/// a JSON path. Unknown keywords are ignored, never guessed.
pub fn validate_against_schema(
    schema: &Value,
    value: &Value,
    path: &str,
    errors: &mut Vec<FieldError>,
) {
    if let Some(want) = schema.get("type") {
        let ok = match want {
            Value::String(t) => type_ok(t, value),
            Value::Array(ts) => ts
                .iter()
                .filter_map(|t| t.as_str())
                .any(|t| type_ok(t, value)),
            _ => true,
        };
        if !ok {
            errors.push(FieldError::new(
                path,
                format!("must be {want}, got {}", type_name(value)),
            ));
            return;
        }
    }
    if let Some(allowed) = schema.get("enum").and_then(|v| v.as_array()) {
        if !allowed.contains(value) {
            errors.push(FieldError::new(
                path,
                format!(
                    "must be one of {}, got {value}",
                    Value::Array(allowed.clone())
                ),
            ));
        }
    }
    if let Some(obj) = value.as_object() {
        if let Some(required) = schema.get("required").and_then(|v| v.as_array()) {
            for field in required.iter().filter_map(|v| v.as_str()) {
                if obj.get(field).is_none_or(|v| v.is_null()) {
                    errors.push(FieldError::new(format!("{path}.{field}"), "is required"));
                }
            }
        }
        let props = schema.get("properties").and_then(|v| v.as_object());
        if let Some(props) = props {
            for (field, spec) in props {
                if let Some(v) = obj.get(field) {
                    if !v.is_null() {
                        validate_against_schema(spec, v, &format!("{path}.{field}"), errors);
                    }
                }
            }
        }
        if schema.get("additionalProperties") == Some(&json!(false)) {
            if let Some(props) = props {
                for field in obj.keys() {
                    // Envelope fields are always allowed alongside
                    // the result body.
                    if !props.contains_key(field)
                        && !matches!(
                            field.as_str(),
                            "task_id"
                                | "idempotency_key"
                                | "input_hash"
                                | "packet_hash"
                                | "provenance"
                        )
                    {
                        errors.push(FieldError::new(
                            format!("{path}.{field}"),
                            "is not allowed by output_schema (additionalProperties: false)",
                        ));
                    }
                }
            }
        }
    }
    if let (Some(items), Some(arr)) = (schema.get("items"), value.as_array()) {
        for (i, item) in arr.iter().enumerate() {
            validate_against_schema(items, item, &format!("{path}[{i}]"), errors);
        }
    }
}

fn non_empty_str<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| obj.get(*k).and_then(|v| v.as_str()))
        .filter(|s| !s.trim().is_empty())
}

/// Validate a parsed result against the packet. Pure: same
/// packet + result + provenance => same errors/preview/hash.
/// Returns (preview, result_hash) on success.
pub fn validate_result(
    record: &Value,
    result: &Value,
    provenance: &Value,
) -> Result<(Value, String), Vec<FieldError>> {
    let mut errors = Vec::new();
    let kind = record["kind"].as_str().unwrap_or("");
    // Provenance: external agent identity is mandatory.
    for field in ["agent", "model", "date"] {
        if non_empty_str(provenance, &[field]).is_none() {
            errors.push(FieldError::new(
                format!("$.provenance.{field}"),
                "is required (provenance {agent, model, date})",
            ));
        }
    }
    if let Some(date) = non_empty_str(provenance, &["date"]) {
        if !is_rfc3339_like(date) {
            errors.push(FieldError::new(
                "$.provenance.date",
                format!("must be RFC3339 or YYYY-MM-DD, got {date:?}"),
            ));
        }
    }
    if !result.is_object() {
        errors.push(FieldError::new("$", "result must be a JSON object"));
        return Err(errors);
    }
    // Envelope identity, when present, must match this packet.
    for (field, want) in [
        ("task_id", record["task_id"].as_str()),
        ("idempotency_key", record["idempotency_key"].as_str()),
        ("input_hash", record["input_hash"].as_str()),
        ("packet_hash", record["packet_hash"].as_str()),
    ] {
        if let Some(got) = result.get(field).and_then(|v| v.as_str()) {
            if Some(got) != want {
                errors.push(FieldError::new(
                    format!("$.{field}"),
                    format!(
                        "does not match this handoff (expected {})",
                        want.unwrap_or("")
                    ),
                ));
            }
        }
    }
    // Declared output schema.
    validate_against_schema(&record["packet"]["output_schema"], result, "$", &mut errors);

    let input = &record["packet"]["input"];
    let preview = match kind {
        "extract_claims" => validate_extract_claims(input, result, &mut errors),
        "review" => {
            if non_empty_str(result, &["summary"]).is_none() {
                errors.push(FieldError::new("$.summary", "must be a non-empty string"));
            }
            let findings = result["findings"].as_array().map(|f| f.len()).unwrap_or(0);
            json!({"decision": result["decision"], "findings": findings})
        }
        "commentary" => {
            let text = non_empty_str(result, &["commentary", "text"]);
            if text.is_none() {
                errors.push(FieldError::new(
                    "$.commentary",
                    "must be a non-empty string",
                ));
            }
            let text = text.unwrap_or("");
            json!({
                "chars": text.chars().count(),
                "words": text.split_whitespace().count(),
                "citations": result["citations"].as_array().map(|c| c.len()).unwrap_or(0),
            })
        }
        _ => json!({"keys": result.as_object().map(|o| o.len()).unwrap_or(0)}),
    };
    if !errors.is_empty() {
        // De-duplicate identical path+message (schema + kind rules
        // can both flag the same field).
        errors.sort_by(|a, b| (&a.path, &a.message).cmp(&(&b.path, &b.message)));
        errors.dedup_by(|a, b| a.path == b.path && a.message == b.message);
        return Err(errors);
    }
    let result_hash =
        sha256_hex(canonical_json(&json!({"result": result, "provenance": provenance})).as_bytes());
    Ok((preview, result_hash))
}

fn validate_extract_claims(input: &Value, result: &Value, errors: &mut Vec<FieldError>) -> Value {
    let content = input["content"].as_str().unwrap_or("");
    let chunks = chunk_texts(input);
    let Some(claims) = result["claims"].as_array() else {
        errors.push(FieldError::new("$.claims", "must be an array of claims"));
        return json!({"claims": 0, "entities": 0, "quotes_verified": 0});
    };
    let mut entities: Vec<String> = Vec::new();
    let mut quotes_verified = 0usize;
    for (i, claim) in claims.iter().enumerate() {
        let base = format!("$.claims[{i}]");
        if !claim.is_object() {
            errors.push(FieldError::new(base, "claim must be an object"));
            continue;
        }
        if non_empty_str(claim, &["text", "claim", "claim_text"]).is_none() {
            errors.push(FieldError::new(
                format!("{base}.text"),
                "must be a non-empty string",
            ));
        }
        match non_empty_str(claim, &["entity", "entity_name"]) {
            Some(entity) => {
                let key = entity.trim().to_lowercase();
                if !entities.contains(&key) {
                    entities.push(key);
                }
            }
            None => errors.push(FieldError::new(
                format!("{base}.entity"),
                "must be a non-empty string",
            )),
        }
        match non_empty_str(claim, &["quote"]) {
            Some(quote) => {
                // Fail closed: exact verbatim substring of the
                // content or of one chunk. No fuzzy matching.
                let in_content = !content.is_empty() && content.contains(quote);
                let in_chunk = chunks.iter().any(|(_, text)| text.contains(quote));
                if in_content || in_chunk {
                    quotes_verified += 1;
                } else {
                    errors.push(FieldError::new(
                        format!("{base}.quote"),
                        "is not an exact substring of the input content/chunks; \
                         quotes must be verbatim",
                    ));
                }
                // span.chunk_id, when given, must name a real chunk
                // that contains the quote.
                if let Some(chunk_id) = claim["span"]["chunk_id"].as_str() {
                    match chunks
                        .iter()
                        .find(|(id, _)| id.as_deref() == Some(chunk_id))
                    {
                        Some((_, text)) if text.contains(quote) => {}
                        Some(_) => errors.push(FieldError::new(
                            format!("{base}.span.chunk_id"),
                            format!("chunk {chunk_id:?} does not contain the quote"),
                        )),
                        None => errors.push(FieldError::new(
                            format!("{base}.span.chunk_id"),
                            format!("unknown chunk {chunk_id:?}"),
                        )),
                    }
                }
            }
            None => errors.push(FieldError::new(
                format!("{base}.quote"),
                "must be a non-empty verbatim quote string",
            )),
        }
        if let Some(span) = claim.get("span").filter(|v| !v.is_null()) {
            let shape_ok = match span {
                Value::Array(pair) => {
                    pair.len() == 2
                        && pair.iter().all(|v| v.as_f64().is_some_and(|n| n >= 0.0))
                        && pair[0].as_f64() < pair[1].as_f64()
                }
                Value::Object(_) => {
                    let start = span["start"].as_f64();
                    let end = span["end"].as_f64();
                    match (start, end) {
                        (Some(s), Some(e)) => s >= 0.0 && s < e,
                        (None, None) => span["chunk_id"].is_string(),
                        _ => false,
                    }
                }
                _ => false,
            };
            if !shape_ok {
                errors.push(FieldError::new(
                    format!("{base}.span"),
                    "must be [start, end] with 0 <= start < end, or {chunk_id?, start, end}",
                ));
            }
        }
        if let Some(confidence) = claim.get("confidence").filter(|v| !v.is_null()) {
            if !confidence
                .as_f64()
                .is_some_and(|c| (0.0..=1.0).contains(&c))
            {
                errors.push(FieldError::new(
                    format!("{base}.confidence"),
                    "must be a number in 0..=1",
                ));
            }
        }
        if let Some(known_at) = claim["known_at"].as_str() {
            if !is_rfc3339_like(known_at) {
                errors.push(FieldError::new(
                    format!("{base}.known_at"),
                    format!("must be RFC3339 or YYYY-MM-DD, got {known_at:?}"),
                ));
            }
        }
    }
    if let Some(declared) = result["entities"].as_array() {
        for (i, entity) in declared.iter().enumerate() {
            match non_empty_str(entity, &["name", "canonical_name"]) {
                Some(name) => {
                    let key = name.trim().to_lowercase();
                    if !entities.contains(&key) {
                        entities.push(key);
                    }
                }
                None => errors.push(FieldError::new(
                    format!("$.entities[{i}].name"),
                    "must be a non-empty string",
                )),
            }
        }
    }
    json!({
        "claims": claims.len(),
        "entities": entities.len(),
        "quotes_verified": quotes_verified,
    })
}

// ---------- submit / reject ----------

/// Submit a result: body {result | result_text, provenance}.
/// Valid -> submitted with preview counts. Re-submitting the
/// same result hash is idempotent; a different valid result
/// replaces a submitted one (audited), never an accepted one.
pub fn submit_result(lake_dir: &FsPath, owner_id: &str, id: &str, body: &Value) -> HResult<Value> {
    mutate_store(lake_dir, |store| {
        expire_sweep(store);
        let record = find_record_mut(store, owner_id, id).ok_or_else(not_found)?;
        let status = record["status"].as_str().unwrap_or("").to_string();
        let kind = record["kind"].as_str().unwrap_or("").to_string();
        let result = if let Some(v) = body.get("result").filter(|v| !v.is_null()) {
            v.clone()
        } else if let Some(text) = body.get("result_text").and_then(|v| v.as_str()) {
            parse_result_text(&kind, text).map_err(HandoffError::Validation)?
        } else {
            return Err(bad("result or result_text is required"));
        };
        let provenance = body
            .get("provenance")
            .filter(|v| v.is_object())
            .cloned()
            .or_else(|| result.get("provenance").filter(|v| v.is_object()).cloned())
            .unwrap_or_else(|| json!({}));
        let (preview, result_hash) =
            validate_result(record, &result, &provenance).map_err(HandoffError::Validation)?;
        match status.as_str() {
            "pending" | "submitted" => {}
            "accepted" => {
                if record["result"]["result_hash"].as_str() == Some(result_hash.as_str()) {
                    let record_clone = record.clone();
                    let store_clone = store.clone();
                    return Ok(detail_view(&store_clone, &record_clone));
                }
                return Err(conflict(
                    "handoff already accepted with a different result; create a new handoff",
                ));
            }
            other => {
                return Err(conflict(format!(
                    "handoff is {other}; results are only accepted while pending/submitted"
                )))
            }
        }
        let resubmitted = status == "submitted"
            && record["result"]["result_hash"].as_str() != Some(result_hash.as_str());
        let now = now_rfc3339();
        record["result"] = json!({
            "result": result,
            "provenance": provenance,
            "result_hash": result_hash,
            "preview": preview,
            "submitted_at": now,
        });
        record["status"] = json!("submitted");
        record["updated_at"] = json!(now);
        let record_clone = record.clone();
        audit(
            store,
            owner_id,
            id,
            if resubmitted {
                "result_resubmitted"
            } else {
                "result_submitted"
            },
            json!({"result_hash": result_hash, "preview": record_clone["result"]["preview"]}),
        );
        Ok(detail_view(store, &record_clone))
    })
}

pub fn reject_handoff(
    lake_dir: &FsPath,
    owner_id: &str,
    id: &str,
    reason: Option<&str>,
) -> HResult<Value> {
    mutate_store(lake_dir, |store| {
        expire_sweep(store);
        let record = find_record_mut(store, owner_id, id).ok_or_else(not_found)?;
        match record["status"].as_str() {
            Some("pending" | "submitted") => {}
            Some("rejected") => {
                let record_clone = record.clone();
                let store_clone = store.clone();
                return Ok(detail_view(&store_clone, &record_clone));
            }
            Some(other) => {
                return Err(conflict(format!(
                    "handoff is {other}; it cannot be rejected"
                )))
            }
            None => return Err(conflict("handoff has no status")),
        }
        let now = now_rfc3339();
        record["status"] = json!("rejected");
        record["rejection"] = json!({"rejected_at": now, "reason": reason});
        record["updated_at"] = json!(now);
        let record_clone = record.clone();
        audit(store, owner_id, id, "rejected", json!({"reason": reason}));
        Ok(detail_view(store, &record_clone))
    })
}

// ---------- accept (ingest) ----------

fn slugify(name: &str) -> String {
    let mut slug = String::new();
    for c in name.trim().chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_matches('-').to_string();
    if slug.is_empty() {
        format!("entity-{}", &sha256_hex(name.as_bytes())[..12])
    } else {
        slug
    }
}

/// Find an existing lake token by a payload field (deterministic
/// claim_id / entity_id), so a retried accept after a crash
/// between token put and record save reuses tokens instead of
/// duplicating them.
async fn find_token_id(
    st: &AppState,
    owner_id: &str,
    color: &str,
    field: &str,
    value: &str,
) -> Result<Option<String>, ApiError> {
    let rows = fetch_all(
        &st.pool,
        "SELECT id, payload_json FROM lake_tokens \
         WHERE owner_id = ? AND color = ? AND payload_json LIKE ?",
        &[
            json!(owner_id),
            json!(color),
            json!(format!("%\"{field}\":\"{value}\"%")),
        ],
    )
    .await?;
    for row in rows {
        if row["payload_json"][field].as_str() == Some(value) {
            return Ok(row["id"].as_str().map(str::to_string));
        }
    }
    Ok(None)
}

/// Accept a submitted handoff. extract_claims ingests Entity +
/// Claim tokens (tier2_llm, human producer, tier_raise_by naming
/// the external agent); other kinds store the output on the
/// record. Idempotent: accepting again with the same result hash
/// returns the recorded token_ids without new tokens.
pub async fn accept_handoff(st: &AppState, owner_id: &str, id: &str) -> HResult<Value> {
    let lake_dir = st.cfg.lake_dir.clone();
    let record = {
        let store = load_fresh(&lake_dir)?;
        find_record(&store, owner_id, id)
            .cloned()
            .ok_or_else(not_found)?
    };
    match record["status"].as_str() {
        Some("accepted") => {
            let store = load_fresh(&lake_dir)?;
            let record = find_record(&store, owner_id, id).ok_or_else(not_found)?;
            return Ok(detail_view(&store, record));
        }
        Some("submitted") => {}
        Some("pending") => return Err(conflict("handoff has no submitted result to accept")),
        Some(other) => {
            return Err(conflict(format!(
                "handoff is {other}; it cannot be accepted"
            )))
        }
        None => return Err(conflict("handoff has no status")),
    }
    let kind = record["kind"].as_str().unwrap_or("").to_string();
    let result = record["result"]["result"].clone();
    let provenance = record["result"]["provenance"].clone();
    let result_hash = record["result"]["result_hash"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let mut token_ids: Vec<String> = Vec::new();
    if kind == "extract_claims" {
        token_ids = ingest_claims(st, owner_id, &record, &result, &provenance, &result_hash)
            .await
            .map_err(HandoffError::Api)?;
    }
    let output = if kind == "extract_claims" {
        json!({
            "claims": record["result"]["preview"]["claims"],
            "entities": record["result"]["preview"]["entities"],
            "token_ids": token_ids,
        })
    } else {
        result.clone()
    };
    mutate_store(&lake_dir, |store| {
        expire_sweep(store);
        let current = find_record_mut(store, owner_id, id).ok_or_else(not_found)?;
        // A concurrent accept may have landed first; same result
        // hash => return its record (token_ids already recorded).
        if current["status"] == "accepted"
            && current["result"]["result_hash"].as_str() == Some(result_hash.as_str())
        {
            let record_clone = current.clone();
            let store_clone = store.clone();
            return Ok(detail_view(&store_clone, &record_clone));
        }
        if current["status"] != "submitted"
            || current["result"]["result_hash"].as_str() != Some(result_hash.as_str())
        {
            return Err(conflict(
                "handoff changed while accepting (result replaced or status moved); review and retry",
            ));
        }
        let now = now_rfc3339();
        current["status"] = json!("accepted");
        current["accepted"] = json!({
            "accepted_at": now,
            "accepted_by": owner_id,
            "result_hash": result_hash,
            "token_ids": token_ids,
            "output": output,
        });
        current["updated_at"] = json!(now);
        let record_clone = current.clone();
        audit(
            store,
            owner_id,
            id,
            "accepted",
            json!({"result_hash": result_hash, "token_ids": token_ids}),
        );
        Ok(detail_view(store, &record_clone))
    })
}

async fn ingest_claims(
    st: &AppState,
    owner_id: &str,
    record: &Value,
    result: &Value,
    provenance: &Value,
    result_hash: &str,
) -> Result<Vec<String>, ApiError> {
    let agent = provenance["agent"].as_str().unwrap_or("external-agent");
    let model = provenance["model"].as_str().unwrap_or("unknown-model");
    let producer = Producer {
        // Owner accept is the human review that may raise tier;
        // the external agent is named in tier_raise_by, never as
        // the raising producer itself.
        kind: "human".into(),
        transition: Some("hitl_handoff_accept".into()),
        run_id: record["origin"]["run_id"].as_str().map(str::to_string),
        tier_raise_by: Some(format!(
            "external_agent:{agent}/{model} via handoff {} (owner-accepted)",
            record["id"].as_str().unwrap_or("")
        )),
    };
    let known_at_default = provenance["date"]
        .as_str()
        .map(normalize_ts)
        .unwrap_or_else(now_rfc3339);
    let claims = result["claims"].as_array().cloned().unwrap_or_default();

    // Entities first (declared + per-claim), de-duplicated by
    // normalised name; entity_id is ticker or slug, deterministic.
    let mut entity_ids: HashMap<String, String> = HashMap::new();
    let mut declared: Vec<Value> = result["entities"].as_array().cloned().unwrap_or_default();
    for claim in &claims {
        if let Some(name) = non_empty_str(claim, &["entity", "entity_name"]) {
            declared.push(json!({
                "name": name,
                "kind": claim["entity_kind"],
                "ticker": claim["ticker"],
                "aliases": claim["aliases"],
            }));
        }
    }
    let mut token_ids = Vec::new();
    for entity in &declared {
        let Some(name) = non_empty_str(entity, &["name", "canonical_name"]) else {
            continue;
        };
        let key = name.trim().to_lowercase();
        if entity_ids.contains_key(&key) {
            continue;
        }
        let entity_id = non_empty_str(entity, &["ticker"])
            .map(|t| t.trim().to_uppercase())
            .unwrap_or_else(|| slugify(name));
        entity_ids.insert(key, entity_id.clone());
        if let Some(existing) =
            find_token_id(st, owner_id, "Entity", "entity_id", &entity_id).await?
        {
            token_ids.push(existing);
            continue;
        }
        let mut payload = json!({
            "entity_id": entity_id,
            "kind": entity["kind"].as_str().unwrap_or("other"),
            "canonical_name": name.trim(),
            "known_at": known_at_default,
            "handoff_id": record["id"],
            "provenance": provenance,
        });
        if let Some(aliases) = entity.get("aliases").filter(|v| v.is_array()) {
            payload["aliases"] = aliases.clone();
        }
        if let Some(ticker) = non_empty_str(entity, &["ticker"]) {
            payload["ticker"] = json!(ticker.trim().to_uppercase());
        }
        let view = put_token(
            st,
            owner_id,
            PutRequest {
                color: "Entity".into(),
                payload,
                known_at: Some(known_at_default.clone()),
                producer: producer.clone(),
                links: vec![],
                supersedes: None,
            },
        )
        .await?;
        if let Some(token_id) = view["id"].as_str() {
            token_ids.push(token_id.to_string());
        }
    }

    for (i, claim) in claims.iter().enumerate() {
        let claim_id = format!(
            "handoff-claim-{}",
            &sha256_hex(format!("{result_hash}:{i}").as_bytes())[..24]
        );
        if let Some(existing) = find_token_id(st, owner_id, "Claim", "claim_id", &claim_id).await? {
            token_ids.push(existing);
            continue;
        }
        let entity_name = non_empty_str(claim, &["entity", "entity_name"]).unwrap_or("");
        let entity_id = entity_ids
            .get(&entity_name.trim().to_lowercase())
            .cloned()
            .unwrap_or_else(|| slugify(entity_name));
        let known_at = claim["known_at"]
            .as_str()
            .map(normalize_ts)
            .unwrap_or_else(|| known_at_default.clone());
        let mut payload = json!({
            "claim_id": claim_id,
            "text": non_empty_str(claim, &["text", "claim", "claim_text"]).unwrap_or(""),
            "entity": entity_name,
            "entity_id": entity_id,
            "quote": claim["quote"],
            "tier": "tier2_llm",
            "known_at": known_at,
            "extractor": agent,
            "extractor_version": model,
            "handoff_id": record["id"],
            "task_id": record["task_id"],
            "input_hash": record["input_hash"],
            "source_refs": record["packet"]["input"]["refs"],
            "provenance": provenance,
        });
        for field in ["direction", "horizon", "confidence", "span"] {
            if let Some(v) = claim.get(field).filter(|v| !v.is_null()) {
                payload[field] = v.clone();
            }
        }
        if let Some(chunk_id) = claim["span"]["chunk_id"].as_str() {
            payload["span_ref"] = json!(chunk_id);
        }
        let view = put_token(
            st,
            owner_id,
            PutRequest {
                color: "Claim".into(),
                payload,
                known_at: Some(known_at),
                producer: producer.clone(),
                links: vec![],
                supersedes: None,
            },
        )
        .await?;
        if let Some(token_id) = view["id"].as_str() {
            token_ids.push(token_id.to_string());
        }
    }
    Ok(token_ids)
}

// ---------- HTTP API ----------

fn respond(result: HResult<Value>, status: StatusCode) -> ApiResult {
    match result {
        Ok(view) => Ok((status, Json(view)).into_response()),
        Err(e) => Ok(e.into_response()),
    }
}

/// POST /api/v1/handoffs
pub async fn create_handoff_api(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(body): Json<Value>,
) -> ApiResult {
    let owner_id = owner(&identity)?;
    let origin = json!({"type": "api"});
    match create_handoff(&st.cfg.lake_dir, &owner_id, &body, origin) {
        Ok((record, created)) => {
            let store = load_fresh(&st.cfg.lake_dir).unwrap_or_else(|_| empty_store());
            let mut view = detail_view(&store, &record);
            view["created"] = json!(created);
            let status = if created {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            };
            Ok((status, Json(view)).into_response())
        }
        Err(e) => Ok(e.into_response()),
    }
}

/// GET /api/v1/handoffs?status=&kind=&limit=
pub async fn list_handoffs_api(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    let owner_id = owner(&identity)?;
    let limit = q.get("limit").and_then(|v| v.parse().ok()).unwrap_or(200);
    match list_handoffs(
        &st.cfg.lake_dir,
        &owner_id,
        q.get("status").map(String::as_str),
        q.get("kind").map(String::as_str),
        limit,
    ) {
        Ok(items) => Ok(Json(json!({"items": items, "count": items.len()})).into_response()),
        Err(e) => Ok(e.into_response()),
    }
}

/// GET /api/v1/handoffs/{id}
pub async fn get_handoff_api(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    let owner_id = owner(&identity)?;
    respond(
        get_handoff(&st.cfg.lake_dir, &owner_id, &id),
        StatusCode::OK,
    )
}

/// GET /api/v1/handoffs/{id}/export.md | export.json
pub async fn export_handoff_api(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path((id, format)): Path<(String, String)>,
) -> ApiResult {
    let owner_id = owner(&identity)?;
    match export_packet(&st.cfg.lake_dir, &owner_id, &id, &format) {
        Ok((body, content_type)) => {
            Ok(([(header::CONTENT_TYPE, content_type)], body).into_response())
        }
        Err(e) => Ok(e.into_response()),
    }
}

/// POST /api/v1/handoffs/{id}/result {result|result_text, provenance}
pub async fn submit_result_api(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    let owner_id = owner(&identity)?;
    respond(
        submit_result(&st.cfg.lake_dir, &owner_id, &id, &body),
        StatusCode::OK,
    )
}

/// POST /api/v1/handoffs/{id}/accept
pub async fn accept_handoff_api(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    let owner_id = owner(&identity)?;
    respond(accept_handoff(&st, &owner_id, &id).await, StatusCode::OK)
}

/// POST /api/v1/handoffs/{id}/reject {reason?}
pub async fn reject_handoff_api(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
    body: Option<Json<Value>>,
) -> ApiResult {
    let owner_id = owner(&identity)?;
    let reason = body
        .as_ref()
        .and_then(|Json(b)| b["reason"].as_str())
        .map(str::to_string);
    respond(
        reject_handoff(&st.cfg.lake_dir, &owner_id, &id, reason.as_deref()),
        StatusCode::OK,
    )
}

// ---------- workflow handler: raxor.hitl_handoff ----------

fn handler_failure(class: &str, message: String, retryable: bool) -> HandlerFailure {
    HandlerFailure {
        error_class: class.into(),
        message,
        retryable,
    }
}

async fn set_park_statuses(st: &AppState, run_id: &str, claim: &Claim, parked: bool) {
    let (execution, task, run) = if parked {
        ("waiting_gate", "waiting_gate", Some("waiting_gate"))
    } else {
        ("claimed", "running", Some("running"))
    };
    let _ = crate::db::execute(
        &st.pool,
        "UPDATE transition_executions SET status = ? WHERE id = ?",
        &[json!(execution), json!(claim.execution_id)],
    )
    .await;
    let _ = crate::db::execute(
        &st.pool,
        "UPDATE tasks SET status = ? WHERE id = ?",
        &[json!(task), json!(claim.task_id)],
    )
    .await;
    if let Some(run_status) = run {
        // Never overwrite a durable cancel/terminal state.
        let _ = crate::db::execute(
            &st.pool,
            "UPDATE workflow_runs SET status = ? WHERE id = ? \
             AND status NOT IN ('cancel_requested', 'cancelled', 'completed', 'failed')",
            &[json!(run_status), json!(run_id)],
        )
        .await;
    }
}

/// `raxor.hitl_handoff` args: {kind?, instructions?, input?,
/// content?, refs?, chunks?, transcript?, transcript_chunks?,
/// output_schema?, example?, ttl_secs?, expires_at?,
/// idempotency_key?, timeout_secs? (default 86400),
/// poll_interval_ms?}. Missing fields fall back to the input
/// token (content/text/transcript/chunks/refs/instructions/
/// kind/output_schema/example); an input token with none of
/// those becomes the content as JSON.
///
/// Creates/finds the handoff (idempotency key
/// `workflow:{run_id}:{transition}`), parks the execution/run in
/// waiting_gate, and polls the store until accepted (output
/// {handoff_id, result, token_ids, packet_hash, result_hash}),
/// rejected/expired (typed failure), cancel, or timeout
/// (`handoff_timeout`, retryable — a retry re-finds the same
/// handoff). Restart-safe: reconciliation releases the claim as
/// safely-retryable and the next attempt re-finds the handoff;
/// the timeout clock restarts on re-drive.
pub(crate) async fn execute_hitl_handoff(
    st: &AppState,
    run_id: &str,
    claim: &Claim,
) -> Result<Value, HandlerFailure> {
    let args = claim.transition.args.clone();
    let run = crate::db::fetch_one(
        &st.pool,
        "SELECT owner_id FROM workflow_runs WHERE id = ?",
        &[json!(run_id)],
    )
    .await
    .map_err(|e| handler_failure("internal", e.to_string(), false))?
    .ok_or_else(|| handler_failure("internal", "workflow run not found".into(), false))?;
    let owner_id = run["owner_id"].as_str().unwrap_or_default().to_string();

    // Merge input token under args (args win).
    let mut body = json!({});
    if let Some((_, payload)) = claim.inputs.first() {
        if let Some(text) = payload.as_str() {
            body["content"] = json!(text);
        } else if payload.is_object() {
            let mut merged = false;
            for field in [
                "kind",
                "instructions",
                "input",
                "content",
                "refs",
                "chunks",
                "transcript",
                "transcript_chunks",
                "output_schema",
                "example",
            ] {
                if let Some(v) = payload.get(field).filter(|v| !v.is_null()) {
                    body[field] = v.clone();
                    merged = true;
                }
            }
            // Common upstream shapes: {text} / {transcript_text}.
            if body.get("content").is_none() && body.get("transcript").is_none() {
                if let Some(text) = payload["text"]
                    .as_str()
                    .or_else(|| payload["transcript_text"].as_str())
                {
                    body["content"] = json!(text);
                    merged = true;
                }
            }
            if !merged {
                body["content"] = json!(serde_json::to_string_pretty(payload).unwrap_or_default());
            }
        }
    }
    if let Some(obj) = args.as_object() {
        for (k, v) in obj {
            if !matches!(k.as_str(), "timeout_secs" | "poll_interval_ms") && !v.is_null() {
                body[k] = v.clone();
            }
        }
    }
    if body.get("kind").is_none() {
        body["kind"] = json!("custom");
    }
    if body.get("idempotency_key").is_none() {
        body["idempotency_key"] = json!(format!("workflow:{run_id}:{}", claim.transition.key));
    }
    let timeout_secs = args["timeout_secs"]
        .as_u64()
        .unwrap_or(DEFAULT_TIMEOUT_SECS)
        .min(30 * 86_400);
    let poll_ms = args["poll_interval_ms"]
        .as_u64()
        .unwrap_or(250)
        .clamp(25, 5000);

    let (record, created) = create_handoff(
        &st.cfg.lake_dir,
        &owner_id,
        &body,
        json!({
            "type": "workflow",
            "run_id": run_id,
            "transition": claim.transition.key,
        }),
    )
    .map_err(|e| handler_failure("validation", e.message(), false))?;
    let handoff_id = record["id"].as_str().unwrap_or_default().to_string();
    let packet_hash = record["packet_hash"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let _ = append_event_standalone(
        st,
        run_id,
        if created {
            "HandoffCreated"
        } else {
            "HandoffWaiting"
        },
        json!({
            "handoff_id": handoff_id,
            "kind": record["kind"],
            "packet_hash": packet_hash,
            "status": record["status"],
            "transition_key": claim.transition.key,
            "timeout_secs": timeout_secs,
        }),
        Some(&claim.execution_id),
        Some(&claim.task_id),
    )
    .await;

    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let mut last_stamp: Option<(u64, i64)> = None;
    let mut current = record;
    loop {
        match current["status"].as_str() {
            Some("accepted") => {
                set_park_statuses(st, run_id, claim, false).await;
                return Ok(json!({
                    "handoff_id": handoff_id,
                    "result": current["result"]["result"],
                    "token_ids": current["accepted"]["token_ids"],
                    "packet_hash": packet_hash,
                    "result_hash": current["result"]["result_hash"],
                    "_handoff": {
                        "kind": current["kind"],
                        "provenance": current["result"]["provenance"],
                        "preview": current["result"]["preview"],
                    },
                }));
            }
            Some("rejected") => {
                set_park_statuses(st, run_id, claim, false).await;
                return Err(handler_failure(
                    "handoff_rejected",
                    format!(
                        "handoff {handoff_id} was rejected by the owner{}",
                        current["rejection"]["reason"]
                            .as_str()
                            .map(|r| format!(": {r}"))
                            .unwrap_or_default()
                    ),
                    false,
                ));
            }
            Some("expired") => {
                set_park_statuses(st, run_id, claim, false).await;
                return Err(handler_failure(
                    "handoff_expired",
                    format!("handoff {handoff_id} expired before it was accepted"),
                    false,
                ));
            }
            _ => {}
        }
        if is_cancel_requested(st, run_id).await {
            return Err(handler_failure(
                "cancelled",
                format!("workflow run cancelled while waiting on handoff {handoff_id}"),
                false,
            ));
        }
        if Instant::now() >= deadline {
            set_park_statuses(st, run_id, claim, false).await;
            return Err(handler_failure(
                "handoff_timeout",
                format!(
                    "handoff {handoff_id} not accepted within {timeout_secs}s \
                     (status {}); the handoff stays open — accept it and retry \
                     the transition to replay the same result",
                    current["status"].as_str().unwrap_or("pending")
                ),
                true,
            ));
        }
        set_park_statuses(st, run_id, claim, true).await;
        tokio::time::sleep(Duration::from_millis(poll_ms)).await;
        // Reload only when the store file changed (mtime+size);
        // expiry is still honoured because load_fresh sweeps, and
        // the deadline above bounds the wait regardless.
        let stamp = std::fs::metadata(store_path(&st.cfg.lake_dir))
            .ok()
            .map(|m| {
                let mtime_ms = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0);
                (m.len(), mtime_ms)
            });
        if stamp != last_stamp {
            last_stamp = stamp;
            if let Ok(store) = load_fresh(&st.cfg.lake_dir) {
                if let Some(fresh) = find_record(&store, &owner_id, &handoff_id) {
                    current = fresh.clone();
                }
            }
        }
    }
}

// ---------- CLI: raxor handoff ... ----------

pub const CLI_HELP: &str = "\
raxor handoff create --kind extract_claims|review|commentary|custom \\
    [--input-file F | --transcript-file F] [--instructions TEXT] \\
    [--refs a,b] [--ttl-secs N] [--idempotency-key K] [--owner ID]
raxor handoff list [--status S] [--kind K] [--owner ID]
raxor handoff export <id> [--format md|json] [--owner ID]
raxor handoff import <id> --result-file F \\
    [--agent NAME] [--model MODEL] [--date RFC3339] [--owner ID]
raxor handoff reject <id> [--reason TEXT] [--owner ID]

Direct lake-file access (lake_dir/handoffs.json; RAXOR_LAKE_DIR).
Owner defaults to $RAXOR_HANDOFF_OWNER or \"bootstrap\" (the
first-run API key owner, so CLI handoffs show in the UI).
import submits a result for owner review; accept via UI/API.
Result files may be JSON or markdown with a ```json fenced block;
provenance may be embedded in the result or given by flags.
";

fn cli_owner(args: &[String]) -> String {
    flag_value(args, "--owner")
        .or_else(|| std::env::var("RAXOR_HANDOFF_OWNER").ok())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "bootstrap".into())
}

fn flag_value(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1).cloned())
        .or_else(|| {
            args.iter()
                .find_map(|a| a.strip_prefix(&format!("{flag}=")).map(str::to_string))
        })
}

/// `raxor handoff ...` dispatch. Returns a process exit code.
pub fn run_cli(args: &[String], lake_dir: &FsPath) -> i32 {
    let owner_id = cli_owner(args);
    let sub = args.get(1).map(String::as_str).unwrap_or("");
    let positional: Vec<&String> = args
        .iter()
        .skip(2)
        .filter(|a| !a.starts_with("--"))
        .collect();
    let outcome: HResult<String> = (|| {
        match sub {
            "create" => {
                let mut body = json!({});
                if let Some(kind) = flag_value(args, "--kind") {
                    body["kind"] = json!(kind);
                }
                if let Some(instructions) = flag_value(args, "--instructions") {
                    body["instructions"] = json!(instructions);
                }
                if let Some(file) = flag_value(args, "--transcript-file") {
                    let text = std::fs::read_to_string(&file)
                        .map_err(|e| bad(format!("read {file}: {e}")))?;
                    body["transcript"] = json!(text);
                    if body.get("kind").is_none() {
                        body["kind"] = json!("extract_claims");
                        body["preset"] = json!("nip_extract_claims");
                    }
                }
                if let Some(file) = flag_value(args, "--input-file") {
                    let text = std::fs::read_to_string(&file)
                        .map_err(|e| bad(format!("read {file}: {e}")))?;
                    // A JSON object file is a create body / input
                    // object; anything else is raw content.
                    match serde_json::from_str::<Value>(&text) {
                        Ok(v)
                            if v.is_object()
                                && (v.get("input").is_some() || v.get("kind").is_some()) =>
                        {
                            for (k, val) in v.as_object().unwrap() {
                                if body.get(k).is_none() {
                                    body[k] = val.clone();
                                }
                            }
                        }
                        Ok(v) if v.is_object() => body["input"] = v,
                        _ => body["content"] = json!(text),
                    }
                }
                if let Some(refs) = flag_value(args, "--refs") {
                    body["refs"] = json!(refs
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>());
                }
                if let Some(ttl) = flag_value(args, "--ttl-secs") {
                    body["ttl_secs"] = json!(ttl
                        .parse::<i64>()
                        .map_err(|_| bad("--ttl-secs must be an integer"))?);
                }
                if let Some(key) = flag_value(args, "--idempotency-key") {
                    body["idempotency_key"] = json!(key);
                }
                let (record, created) =
                    create_handoff(lake_dir, &owner_id, &body, json!({"type": "cli"}))?;
                Ok(format!(
                    "{} {} kind={} status={} packet_hash={}\nexport: raxor handoff export {}",
                    if created { "created" } else { "existing" },
                    record["id"].as_str().unwrap_or(""),
                    record["kind"].as_str().unwrap_or(""),
                    record["status"].as_str().unwrap_or(""),
                    record["packet_hash"].as_str().unwrap_or(""),
                    record["id"].as_str().unwrap_or(""),
                ))
            }
            "list" => {
                let items = list_handoffs(
                    lake_dir,
                    &owner_id,
                    flag_value(args, "--status").as_deref(),
                    flag_value(args, "--kind").as_deref(),
                    200,
                )?;
                if items.is_empty() {
                    return Ok(format!("no handoffs for owner {owner_id}"));
                }
                Ok(items
                    .iter()
                    .map(|i| {
                        format!(
                            "{} {} {} created={} expires={}",
                            i["id"].as_str().unwrap_or(""),
                            i["kind"].as_str().unwrap_or(""),
                            i["status"].as_str().unwrap_or(""),
                            i["created_at"].as_str().unwrap_or(""),
                            i["expires_at"].as_str().unwrap_or("never"),
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
            "export" => {
                let id = positional
                    .first()
                    .ok_or_else(|| bad("export needs a handoff id"))?;
                let format = flag_value(args, "--format").unwrap_or_else(|| "md".into());
                let (body, _) = export_packet(lake_dir, &owner_id, id, &format)?;
                Ok(body)
            }
            "import" => {
                let id = positional
                    .first()
                    .ok_or_else(|| bad("import needs a handoff id"))?;
                let file = flag_value(args, "--result-file")
                    .ok_or_else(|| bad("import needs --result-file F"))?;
                let text =
                    std::fs::read_to_string(&file).map_err(|e| bad(format!("read {file}: {e}")))?;
                let mut body = json!({"result_text": text});
                let mut provenance = json!({});
                if let Some(agent) = flag_value(args, "--agent") {
                    provenance["agent"] = json!(agent);
                }
                if let Some(model) = flag_value(args, "--model") {
                    provenance["model"] = json!(model);
                }
                provenance["date"] = json!(flag_value(args, "--date").unwrap_or_else(now_rfc3339));
                if provenance.get("agent").is_some() || provenance.get("model").is_some() {
                    body["provenance"] = provenance;
                }
                let view = submit_result(lake_dir, &owner_id, id, &body)?;
                Ok(format!(
                    "submitted {} status={} preview={} result_hash={}\naccept via UI/API: POST /api/v1/handoffs/{}/accept",
                    view["id"].as_str().unwrap_or(""),
                    view["status"].as_str().unwrap_or(""),
                    view["preview"],
                    view["result_hash"].as_str().unwrap_or(""),
                    view["id"].as_str().unwrap_or(""),
                ))
            }
            "reject" => {
                let id = positional
                    .first()
                    .ok_or_else(|| bad("reject needs a handoff id"))?;
                let view = reject_handoff(
                    lake_dir,
                    &owner_id,
                    id,
                    flag_value(args, "--reason").as_deref(),
                )?;
                Ok(format!(
                    "rejected {} status={}",
                    view["id"].as_str().unwrap_or(""),
                    view["status"].as_str().unwrap_or("")
                ))
            }
            "" | "help" | "--help" | "-h" => Ok(CLI_HELP.to_string()),
            other => Err(bad(format!(
                "unknown handoff subcommand {other:?}\n{CLI_HELP}"
            ))),
        }
    })();
    match outcome {
        Ok(text) => {
            println!("{text}");
            0
        }
        Err(e) => {
            eprintln!("error: {}", e.message());
            if let HandoffError::Validation(errors) = &e {
                for error in errors {
                    eprintln!("  {}: {}", error.path, error.message);
                }
            }
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_lake() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("raxor-handoff-test-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn extract_body() -> Value {
        json!({
            "kind": "extract_claims",
            "transcript": "Acme said we are raising our full-year guidance today.\n\nBeta Corp cut its outlook.",
            "refs": ["podcast:ep1"],
        })
    }

    fn provenance() -> Value {
        json!({"agent": "external-chat", "model": "some-model", "date": "2027-01-01T00:00:00Z"})
    }

    #[test]
    fn nip_preset_chunks_and_packet_shape() {
        let lake = temp_lake();
        let (record, created) =
            create_handoff(&lake, "owner1", &extract_body(), json!({"type": "api"})).unwrap();
        assert!(created);
        assert_eq!(record["status"], "pending");
        let packet = &record["packet"];
        assert_eq!(packet["schema_version"], 1);
        assert_eq!(packet["task_id"], record["id"]);
        assert_eq!(packet["provenance_required"], true);
        assert!(packet["input"]["chunks"].as_array().unwrap().len() >= 2);
        assert_eq!(packet["input"]["chunks"][0]["id"], "chunk-1");
        assert!(!packet["input_hash"].as_str().unwrap().is_empty());
        assert!(!packet["packet_hash"].as_str().unwrap().is_empty());
        assert!(packet["instructions"].as_str().unwrap().contains("EXACT"));
        assert_eq!(packet["output_schema"]["required"], json!(["claims"]));
        assert!(packet["example"]["claims"].is_array());
        // Export carries the return contract.
        let (md, _) = export_packet(&lake, "owner1", record["id"].as_str().unwrap(), "md").unwrap();
        assert!(md.contains("How to reply"));
        assert!(md.contains("exact verbatim substring"));
        assert!(md.contains("chunk-1"));
        // Owner scoping: another owner sees nothing.
        assert!(get_handoff(&lake, "owner2", record["id"].as_str().unwrap()).is_err());
        assert_eq!(
            list_handoffs(&lake, "owner2", None, None, 10)
                .unwrap()
                .len(),
            0
        );
    }

    #[test]
    fn create_idempotent_and_conflicting_key() {
        let lake = temp_lake();
        let mut body = extract_body();
        body["idempotency_key"] = json!("key-1");
        let (a, created_a) = create_handoff(&lake, "o", &body, json!({"type": "api"})).unwrap();
        let (b, created_b) = create_handoff(&lake, "o", &body, json!({"type": "api"})).unwrap();
        assert!(created_a && !created_b);
        assert_eq!(a["id"], b["id"]);
        body["transcript"] = json!("Different content entirely.");
        assert!(create_handoff(&lake, "o", &body, json!({"type": "api"})).is_err());
    }

    #[test]
    fn valid_quote_submits_invalid_quote_fails_closed() {
        let lake = temp_lake();
        let (record, _) =
            create_handoff(&lake, "o", &extract_body(), json!({"type": "api"})).unwrap();
        let id = record["id"].as_str().unwrap();
        let good = json!({
            "result": {"claims": [{
                "text": "Acme raised guidance",
                "entity": "Acme",
                "quote": "we are raising our full-year guidance",
            }]},
            "provenance": provenance(),
        });
        let view = submit_result(&lake, "o", id, &good).unwrap();
        assert_eq!(view["status"], "submitted");
        assert_eq!(view["preview"]["claims"], 1);
        assert_eq!(view["preview"]["quotes_verified"], 1);

        let bad_quote = json!({
            "result": {"claims": [{
                "text": "Acme raised guidance",
                "entity": "Acme",
                "quote": "we raised guidance a lot",
            }]},
            "provenance": provenance(),
        });
        match submit_result(&lake, "o", id, &bad_quote) {
            Err(HandoffError::Validation(errors)) => {
                assert!(
                    errors.iter().any(|e| e.path == "$.claims[0].quote"),
                    "{errors:?}"
                );
            }
            other => panic!("expected validation errors, got {other:?}"),
        }
        // Failed submit leaves the previous submitted result intact.
        let view = get_handoff(&lake, "o", id).unwrap();
        assert_eq!(view["status"], "submitted");
        assert_eq!(view["preview"]["claims"], 1);
    }

    #[test]
    fn fenced_markdown_and_provenance_and_envelope_checks() {
        let lake = temp_lake();
        let (record, _) =
            create_handoff(&lake, "o", &extract_body(), json!({"type": "api"})).unwrap();
        let id = record["id"].as_str().unwrap().to_string();
        let fenced = format!(
            "Here you go:\n\n```json\n{{\"task_id\": \"{id}\", \"claims\": [{{\"text\": \"Beta cut outlook\", \"entity\": \"Beta Corp\", \"quote\": \"Beta Corp cut its outlook\", \"span\": {{\"chunk_id\": \"chunk-2\"}}}}], \"provenance\": {{\"agent\": \"chat\", \"model\": \"m1\", \"date\": \"2027-01-01\"}}}}\n```\n"
        );
        let view = submit_result(&lake, "o", &id, &json!({"result_text": fenced})).unwrap();
        assert_eq!(view["status"], "submitted");
        assert_eq!(view["provenance"]["agent"], "chat");

        // Wrong task_id + missing provenance fields are line errors.
        let wrong = json!({
            "result": {"task_id": "nope", "claims": []},
            "provenance": {"agent": "chat"},
        });
        match submit_result(&lake, "o", &id, &wrong) {
            Err(HandoffError::Validation(errors)) => {
                let paths: Vec<&str> = errors.iter().map(|e| e.path.as_str()).collect();
                assert!(paths.contains(&"$.task_id"), "{paths:?}");
                assert!(paths.contains(&"$.provenance.model"), "{paths:?}");
                assert!(paths.contains(&"$.provenance.date"), "{paths:?}");
            }
            other => panic!("expected validation errors, got {other:?}"),
        }
        // Non-JSON text for extract_claims fails closed.
        assert!(matches!(
            submit_result(
                &lake,
                "o",
                &id,
                &json!({"result_text": "no json here", "provenance": provenance()})
            ),
            Err(HandoffError::Validation(_))
        ));
    }

    #[test]
    fn review_commentary_custom_and_expiry() {
        let lake = temp_lake();
        let (review, _) = create_handoff(
            &lake,
            "o",
            &json!({"kind": "review", "content": "diff...", "ttl_secs": 3600}),
            json!({"type": "api"}),
        )
        .unwrap();
        let view = submit_result(
            &lake,
            "o",
            review["id"].as_str().unwrap(),
            &json!({
                "result": {"decision": "approve", "summary": "ok", "findings": []},
                "provenance": provenance(),
            }),
        )
        .unwrap();
        assert_eq!(view["preview"]["decision"], "approve");
        // Bad decision enum rejected by schema.
        assert!(submit_result(
            &lake,
            "o",
            review["id"].as_str().unwrap(),
            &json!({"result": {"decision": "maybe", "summary": "?"}, "provenance": provenance()}),
        )
        .is_err());

        let (commentary, _) = create_handoff(
            &lake,
            "o",
            &json!({"kind": "commentary", "content": "earnings", "expires_at": "2020-01-01T00:00:00Z"}),
            json!({"type": "api"}),
        )
        .unwrap();
        // Already past expiry: lazy sweep marks it expired and
        // submission is refused.
        let view = get_handoff(&lake, "o", commentary["id"].as_str().unwrap()).unwrap();
        assert_eq!(view["status"], "expired");
        assert!(submit_result(
            &lake,
            "o",
            commentary["id"].as_str().unwrap(),
            &json!({"result_text": "nice quarter", "provenance": provenance()}),
        )
        .is_err());

        let (custom, _) = create_handoff(
            &lake,
            "o",
            &json!({
                "kind": "custom",
                "content": "summarise",
                "output_schema": {"type": "object", "required": ["summary"], "properties": {"summary": {"type": "string"}}},
            }),
            json!({"type": "api"}),
        )
        .unwrap();
        assert!(submit_result(
            &lake,
            "o",
            custom["id"].as_str().unwrap(),
            &json!({"result": {}, "provenance": provenance()}),
        )
        .is_err());
        let view = submit_result(
            &lake,
            "o",
            custom["id"].as_str().unwrap(),
            &json!({"result": {"summary": "done"}, "provenance": provenance()}),
        )
        .unwrap();
        assert_eq!(view["status"], "submitted");
    }

    #[test]
    fn ui_kind_and_field_aliases() {
        let lake = temp_lake();
        // UI card shape: kind suggestion + input_content/input_refs.
        let (record, _) = create_handoff(
            &lake,
            "o",
            &json!({
                "kind": "nip_extract",
                "instructions": "",
                "input_content": "Acme said we are raising guidance.",
                "input_refs": ["podcast:ep1"],
            }),
            json!({"type": "api"}),
        )
        .unwrap();
        assert_eq!(record["kind"], "extract_claims");
        assert_eq!(record["packet"]["input"]["refs"], json!(["podcast:ep1"]));
        assert!(record["packet"]["input"]["chunks"].is_array());
        assert!(!record["packet"]["instructions"]
            .as_str()
            .unwrap()
            .is_empty());
        let (generic, _) = create_handoff(
            &lake,
            "o",
            &json!({"kind": "generic", "instructions": "do it", "input_content": "x"}),
            json!({"type": "api"}),
        )
        .unwrap();
        assert_eq!(generic["kind"], "custom");
    }

    #[test]
    fn reject_and_audit_trail() {
        let lake = temp_lake();
        let (record, _) =
            create_handoff(&lake, "o", &extract_body(), json!({"type": "cli"})).unwrap();
        let id = record["id"].as_str().unwrap();
        let view = reject_handoff(&lake, "o", id, Some("not now")).unwrap();
        assert_eq!(view["status"], "rejected");
        // Idempotent reject; submit after reject refused.
        assert!(reject_handoff(&lake, "o", id, None).is_ok());
        assert!(submit_result(
            &lake,
            "o",
            id,
            &json!({"result": {"claims": []}, "provenance": provenance()}),
        )
        .is_err());
        let events: Vec<&str> = view["audit_events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["event"].as_str().unwrap())
            .collect();
        assert_eq!(events, ["created", "rejected"]);
    }
}
