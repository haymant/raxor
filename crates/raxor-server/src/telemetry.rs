//! Measurement persistence + APIs (WORKFLOW-ADR Waves R3–R5):
//! usage accounting, task timing, resource samples, admission
//! decisions. Pure aggregation/decision logic lives in
//! `raxor-execution` (`usage` / `timing` / `resource` /
//! `admission` / `local_model`); this module owns SQL, OS sampling,
//! and HTTP shapes. Unknown measurements stay `None`/NULL — never
//! zero (§11, §15.18).

use crate::auth::AuthIdentity;
use crate::db::{execute, fetch_all, fetch_one, Db};
use crate::routes::{err, not_found, ApiError, ApiResult};
use crate::AppState;
use axum::{
    extract::{Extension, Query, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use raxor_core::now_rfc3339;
use raxor_execution::usage::{normalize, page, reconcile, UsageCursor};
use raxor_execution::{
    AccountingSource, RecordOutcome, UsageCompleteness, UsageRecord, UsageSemantics,
};
use serde_json::{json, Value};
use std::collections::HashMap;

pub fn owner_of(identity: &Option<Extension<AuthIdentity>>) -> Result<String, ApiError> {
    identity
        .as_ref()
        .map(|Extension(id)| id.key_id.clone())
        .filter(|k| !k.is_empty())
        .ok_or_else(|| err(StatusCode::UNAUTHORIZED, "authenticated identity required"))
}

fn source_str(s: AccountingSource) -> &'static str {
    match s {
        AccountingSource::ProviderReported => "provider_reported",
        AccountingSource::TokenizerCounted => "tokenizer_counted",
        AccountingSource::Estimated => "estimated",
    }
}
fn completeness_str(c: UsageCompleteness) -> &'static str {
    match c {
        UsageCompleteness::Complete => "complete",
        UsageCompleteness::Partial => "partial",
        UsageCompleteness::Unknown => "unknown",
    }
}
fn semantics_str(s: UsageSemantics) -> &'static str {
    match s {
        UsageSemantics::Delta => "delta",
        UsageSemantics::Snapshot => "snapshot",
    }
}

fn opt_i64(v: Option<u64>) -> Value {
    v.map(|n| json!(n as i64)).unwrap_or(Value::Null)
}
fn opt_str(v: &Option<String>) -> Value {
    v.clone().map(|s| json!(s)).unwrap_or(Value::Null)
}

/// Persist one usage record idempotently (`usage_id` PK).
/// Completeness is re-derived here, never trusted from the caller.
pub async fn record_usage(
    pool: &Db,
    owner_id: Option<&str>,
    record: UsageRecord,
) -> anyhow::Result<RecordOutcome> {
    let record = normalize(record);
    let rows = execute(
        pool,
        "INSERT INTO usage_records (id, owner_id, task_id, run_id, \
         workflow_run_id, workflow_template_id, conversation_id, \
         request_order, timestamp_ms, provider_id, model, api, \
         input_tokens, output_tokens, cached_tokens, \
         context_used_tokens, context_size_tokens, cost_amount, \
         cost_currency, input_budget, output_budget, semantics, \
         accounting_source, completeness, created_at) \
         VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) \
         ON CONFLICT(id) DO NOTHING",
        &[
            json!(record.usage_id),
            opt_str(&owner_id.map(str::to_string)),
            opt_str(&record.task_id),
            opt_str(&record.run_id),
            opt_str(&record.workflow_run_id),
            opt_str(&record.workflow_template_id),
            opt_str(&record.conversation_id),
            json!(record.request_order as i64),
            json!(record.timestamp_ms as i64),
            opt_str(&record.provider_id),
            opt_str(&record.model),
            opt_str(&record.api),
            opt_i64(record.input_tokens),
            opt_i64(record.output_tokens),
            opt_i64(record.cached_tokens),
            opt_i64(record.context_used_tokens),
            opt_i64(record.context_size_tokens),
            record.cost_amount.map(|c| json!(c)).unwrap_or(Value::Null),
            opt_str(&record.cost_currency),
            opt_i64(record.input_budget.map(u64::from)),
            opt_i64(record.output_budget.map(u64::from)),
            json!(semantics_str(record.semantics)),
            json!(source_str(record.accounting_source)),
            json!(completeness_str(record.completeness)),
            json!(now_rfc3339()),
        ],
    )
    .await?;
    Ok(if rows > 0 {
        RecordOutcome::Recorded
    } else {
        RecordOutcome::Duplicate
    })
}

pub fn row_to_usage_record(row: &Value) -> UsageRecord {
    let s = |k: &str| row[k].as_str().map(str::to_string);
    let u = |k: &str| row[k].as_i64().filter(|n| *n >= 0).map(|n| n as u64);
    UsageRecord {
        usage_id: s("id").unwrap_or_default(),
        task_id: s("task_id"),
        run_id: s("run_id"),
        workflow_run_id: s("workflow_run_id"),
        workflow_template_id: s("workflow_template_id"),
        conversation_id: s("conversation_id"),
        request_order: u("request_order").unwrap_or(0),
        timestamp_ms: u("timestamp_ms").unwrap_or(0),
        provider_id: s("provider_id"),
        model: s("model"),
        api: s("api"),
        input_tokens: u("input_tokens"),
        output_tokens: u("output_tokens"),
        cached_tokens: u("cached_tokens"),
        context_used_tokens: u("context_used_tokens"),
        context_size_tokens: u("context_size_tokens"),
        cost_amount: row["cost_amount"].as_f64(),
        cost_currency: s("cost_currency"),
        input_budget: u("input_budget").map(|n| n as u32),
        output_budget: u("output_budget").map(|n| n as u32),
        semantics: if row["semantics"] == "snapshot" {
            UsageSemantics::Snapshot
        } else {
            UsageSemantics::Delta
        },
        accounting_source: match row["accounting_source"].as_str() {
            Some("provider_reported") => AccountingSource::ProviderReported,
            Some("tokenizer_counted") => AccountingSource::TokenizerCounted,
            _ => AccountingSource::Estimated,
        },
        completeness: match row["completeness"].as_str() {
            Some("complete") => UsageCompleteness::Complete,
            Some("partial") => UsageCompleteness::Partial,
            _ => UsageCompleteness::Unknown,
        },
    }
}

const USAGE_FILTERS: [&str; 6] = [
    "task_id",
    "run_id",
    "workflow_run_id",
    "workflow_template_id",
    "conversation_id",
    "provider_id",
];

/// Fetch usage records for an owner with optional dimension
/// filters. Capped; `truncated` says whether the cap was hit so
/// aggregates are never silently partial.
pub async fn fetch_usage(
    pool: &Db,
    owner_id: &str,
    filters: &HashMap<String, String>,
) -> anyhow::Result<(Vec<UsageRecord>, bool)> {
    let mut sql =
        "SELECT * FROM usage_records WHERE (owner_id = ? OR owner_id IS NULL OR owner_id = 'local')".to_string();
    let mut binds = vec![json!(owner_id)];
    for key in USAGE_FILTERS {
        if let Some(value) = filters.get(key) {
            sql.push_str(&format!(" AND {key} = ?"));
            binds.push(json!(value));
        }
    }
    sql.push_str(" ORDER BY timestamp_ms, request_order, id LIMIT 10001");
    let rows = fetch_all(pool, &sql, &binds).await?;
    let truncated = rows.len() > 10_000;
    Ok((
        rows.iter().take(10_000).map(row_to_usage_record).collect(),
        truncated,
    ))
}

/// Usage summary embedded in a workflow-run snapshot: stats +
/// per-task reconciliation for that run.
pub fn usage_summary_json(records: &[UsageRecord]) -> Value {
    let rec = reconcile(records);
    json!({
        "stats": rec.total,
        "by_task": rec.by_task,
        "reconciles": rec.reconciles,
        "discrepancies": rec.discrepancies,
    })
}

/// POST /api/v1/usage-records — adapter-facing record endpoint.
/// Body is a `UsageRecord`; `usage_id` is the idempotency key, so a
/// replayed record returns `duplicate` and changes nothing.
/// Dimension ids, when present, must belong to the caller.
pub async fn post_usage_record(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(body): Json<Value>,
) -> ApiResult {
    let owner_id = owner_of(&identity)?;
    let record: UsageRecord = serde_json::from_value(body).map_err(|e| {
        err(
            StatusCode::BAD_REQUEST,
            format!("invalid usage record: {e}"),
        )
    })?;
    if record.usage_id.is_empty() || record.usage_id.len() > 256 {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "usage_id is required (max 256 chars)",
        ));
    }
    // Ownership checks for the dimensions that have owners.
    if let Some(wfr) = &record.workflow_run_id {
        fetch_one(
            &st.pool,
            "SELECT id FROM workflow_runs WHERE id = ? AND owner_id = ?",
            &[json!(wfr), json!(owner_id)],
        )
        .await?
        .ok_or_else(|| not_found("workflow run"))?;
    }
    if let Some(tpl) = &record.workflow_template_id {
        fetch_one(
            &st.pool,
            "SELECT id FROM workflow_templates WHERE id = ? AND owner_id = ?",
            &[json!(tpl), json!(owner_id)],
        )
        .await?
        .ok_or_else(|| not_found("workflow template"))?;
    }
    if let Some(conv) = &record.conversation_id {
        let row = fetch_one(
            &st.pool,
            "SELECT created_by_key_id, owner_id FROM conversations WHERE id = ?",
            &[json!(conv)],
        )
        .await?
        .ok_or_else(|| not_found("conversation"))?;
        let creator = row["created_by_key_id"]
            .as_str()
            .or_else(|| row["owner_id"].as_str());
        if let Some(creator) = creator {
            if creator != owner_id && creator != "local" {
                return Err(not_found("conversation"));
            }
        }
    }
    let outcome = record_usage(&st.pool, Some(&owner_id), record.clone()).await?;
    let stored = normalize(record);
    Ok(Json(json!({
        "outcome": outcome,
        "record": stored,
    }))
    .into_response())
}

/// GET /api/v1/usage-records?task_id=&run_id=&workflow_run_id=
///   &workflow_template_id=&conversation_id=&provider_id=
///   &limit=&cursor_timestamp_ms=&cursor_id=
/// Returns a stable cursor page plus stats and the full
/// reconciliation over the filtered set.
pub async fn list_usage_records(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    let owner_id = owner_of(&identity)?;
    let (records, truncated) = fetch_usage(&st.pool, &owner_id, &q).await?;
    let cursor = match (q.get("cursor_timestamp_ms"), q.get("cursor_id")) {
        (Some(ts), Some(id)) => Some(UsageCursor {
            timestamp_ms: ts.parse().unwrap_or(0),
            id: id.clone(),
        }),
        _ => None,
    };
    let limit = q.get("limit").and_then(|v| v.parse::<usize>().ok());
    let page = page(&records, limit, cursor.as_ref());
    let rec = reconcile(&records);
    Ok(Json(json!({
        "items": page.records,
        "next_cursor": page.next_cursor,
        "has_more": page.has_more,
        "limit": page.limit,
        "truncated": truncated,
        "stats": rec.total,
        "reconciliation": rec,
    }))
    .into_response())
}

// ---------- Wave R4: OS resource monitor ----------

use raxor_core::new_id;
use raxor_execution::resource::{
    metric_points, scope_key, BucketKind, HOURLY_RETENTION_MS, HOUR_BUCKET_MS,
    MAX_RAW_SAMPLES_PER_TASK, MINUTE_BUCKET_MS, MINUTE_RETENTION_MS,
};
use raxor_execution::{
    BoxFuture, ExecutorResult, ResourceMonitor, ResourceSample, ResourceScope, SampleValidity,
};
use std::sync::Mutex;
use std::time::Instant;

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Parsed `/proc/<pid>/stat` fields we use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcStat {
    pub pid: u32,
    pub ppid: u32,
    pub cpu_ticks: u64,
    pub rss_pages: i64,
}

/// Parse Linux `/proc/<pid>/stat`. `comm` may contain spaces and
/// parentheses, so fields are taken after the last `)`.
pub fn parse_proc_stat(text: &str) -> Option<ProcStat> {
    let open = text.find('(')?;
    let pid: u32 = text[..open].trim().parse().ok()?;
    let close = text.rfind(')')?;
    let fields: Vec<&str> = text[close + 1..].split_whitespace().collect();
    // fields[0]=state(3) [1]=ppid(4) [11]=utime(14) [12]=stime(15)
    // [21]=rss pages(24)
    if fields.len() < 22 {
        return None;
    }
    Some(ProcStat {
        pid,
        ppid: fields[1].parse().ok()?,
        cpu_ticks: fields[11].parse::<u64>().ok()? + fields[12].parse::<u64>().ok()?,
        rss_pages: fields[21].parse().ok()?,
    })
}

/// Parse `VmRSS:`/`VmHWM:` (kB) from `/proc/<pid>/status`.
pub fn parse_proc_status_kb(text: &str, key: &str) -> Option<u64> {
    text.lines().find_map(|line| {
        let rest = line.strip_prefix(key)?.strip_prefix(':')?;
        rest.split_whitespace().next()?.parse::<u64>().ok()
    })
}

/// Parse `MemAvailable:` (kB) from `/proc/meminfo`.
pub fn parse_meminfo_available_kb(text: &str) -> Option<u64> {
    parse_proc_status_kb(text, "MemAvailable")
}

/// Root pid + all descendants from a (pid, ppid) table.
pub fn pid_tree(root: u32, table: &[(u32, u32)]) -> Vec<u32> {
    let mut out = vec![root];
    let mut frontier = vec![root];
    while let Some(parent) = frontier.pop() {
        for (pid, ppid) in table {
            if *ppid == parent && !out.contains(pid) {
                out.push(*pid);
                frontier.push(*pid);
            }
        }
    }
    out
}

/// Parse one `ps -axo pid=,ppid=,rss=,time=` line (macOS):
/// rss is KiB, time is `[[dd-]hh:]mm:ss[.ff]`.
pub fn parse_ps_line(line: &str) -> Option<(u32, u32, u64, u64)> {
    let parts: Vec<&str> = line.split_whitespace().collect();
    if parts.len() < 4 {
        return None;
    }
    let pid: u32 = parts[0].parse().ok()?;
    let ppid: u32 = parts[1].parse().ok()?;
    let rss_kb: u64 = parts[2].parse().ok()?;
    let cpu_ms = parse_ps_time_ms(parts[3])?;
    Some((pid, ppid, rss_kb, cpu_ms))
}

pub fn parse_ps_time_ms(text: &str) -> Option<u64> {
    let (days, rest) = match text.split_once('-') {
        Some((d, rest)) => (d.parse::<u64>().ok()?, rest),
        None => (0, text),
    };
    let parts: Vec<&str> = rest.split(':').collect();
    let (hours, minutes, seconds) = match parts.len() {
        3 => (
            parts[0].parse::<u64>().ok()?,
            parts[1].parse::<u64>().ok()?,
            parts[2],
        ),
        2 => (0, parts[0].parse::<u64>().ok()?, parts[1]),
        _ => return None,
    };
    let (secs, frac_ms) = match seconds.split_once('.') {
        Some((s, f)) => {
            let mut frac = f.to_string();
            frac.truncate(3);
            while frac.len() < 3 {
                frac.push('0');
            }
            (s.parse::<u64>().ok()?, frac.parse::<u64>().ok()?)
        }
        None => (seconds.parse::<u64>().ok()?, 0),
    };
    Some((((days * 24 + hours) * 60 + minutes) * 60 + secs) * 1000 + frac_ms)
}

/// Parse macOS `vm_stat`: page size + free/inactive/speculative
/// pages -> approximate available bytes. Labelled approximate by
/// the caller; never presented as exact.
pub fn parse_vm_stat_available(text: &str) -> Option<u64> {
    let page_size: u64 = text
        .lines()
        .next()?
        .split("page size of")
        .nth(1)?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    let pages = |key: &str| -> u64 {
        text.lines()
            .find_map(|line| {
                let rest = line.strip_prefix(key)?.strip_prefix(':')?;
                rest.trim().trim_end_matches('.').parse::<u64>().ok()
            })
            .unwrap_or(0)
    };
    let total_pages = pages("Pages free") + pages("Pages inactive") + pages("Pages speculative");
    (total_pages > 0).then(|| total_pages * page_size)
}

/// Linux `/proc` CPU ticks per second (only used by the Linux
/// process-tree reader; cfg-gated so macOS builds stay warning-free).
#[cfg(target_os = "linux")]
fn clk_tck() -> u64 {
    static TICKS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *TICKS.get_or_init(|| {
        std::process::Command::new("getconf")
            .arg("CLK_TCK")
            .output()
            .ok()
            .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse().ok())
            .filter(|n: &u64| *n > 0)
            .unwrap_or(100)
    })
}

/// Linux page size for `/proc` RSS pages (Linux reader only).
#[cfg(target_os = "linux")]
fn page_size_bytes() -> u64 {
    static SIZE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *SIZE.get_or_init(|| {
        std::process::Command::new("getconf")
            .arg("PAGESIZE")
            .output()
            .ok()
            .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse().ok())
            .filter(|n: &u64| *n > 0)
            .unwrap_or(4096)
    })
}

struct ProcReading {
    cpu_time_ms: u64,
    rss_bytes: u64,
    peak_rss_bytes: Option<u64>,
    partial: bool,
}

#[cfg(target_os = "linux")]
fn read_process_tree(root_pid: u32) -> Option<ProcReading> {
    let mut table: Vec<(u32, u32)> = Vec::new();
    let mut stats: HashMap<u32, ProcStat> = HashMap::new();
    for entry in std::fs::read_dir("/proc").ok()?.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if let Ok(text) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            if let Some(stat) = parse_proc_stat(&text) {
                table.push((stat.pid, stat.ppid));
                stats.insert(stat.pid, stat);
            }
        }
    }
    if !stats.contains_key(&root_pid) {
        return None; // root gone: unknown, never zero
    }
    let tree = pid_tree(root_pid, &table);
    let ticks = clk_tck();
    let page = page_size_bytes();
    let mut cpu_time_ms = 0u64;
    let mut rss_bytes = 0u64;
    let mut peak: Option<u64> = None;
    let mut partial = false;
    for pid in &tree {
        match stats.get(pid) {
            Some(stat) => {
                cpu_time_ms += stat.cpu_ticks * 1000 / ticks;
                if stat.rss_pages > 0 {
                    rss_bytes += stat.rss_pages as u64 * page;
                }
                if let Ok(status) = std::fs::read_to_string(format!("/proc/{pid}/status")) {
                    if let Some(hwm_kb) = parse_proc_status_kb(&status, "VmHWM") {
                        peak = Some(peak.unwrap_or(0) + hwm_kb * 1024);
                    } else {
                        partial = true;
                    }
                } else {
                    partial = true;
                }
            }
            None => partial = true,
        }
    }
    Some(ProcReading {
        cpu_time_ms,
        rss_bytes,
        peak_rss_bytes: peak,
        partial,
    })
}

#[cfg(target_os = "macos")]
fn read_process_tree(root_pid: u32) -> Option<ProcReading> {
    let output = std::process::Command::new("ps")
        .args(["-axo", "pid=,ppid=,rss=,time="])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let mut table = Vec::new();
    let mut rows: HashMap<u32, (u64, u64)> = HashMap::new();
    for line in text.lines() {
        if let Some((pid, ppid, rss_kb, cpu_ms)) = parse_ps_line(line) {
            table.push((pid, ppid));
            rows.insert(pid, (rss_kb, cpu_ms));
        }
    }
    if !rows.contains_key(&root_pid) {
        return None;
    }
    let tree = pid_tree(root_pid, &table);
    let mut cpu_time_ms = 0u64;
    let mut rss_bytes = 0u64;
    let mut partial = false;
    for pid in &tree {
        match rows.get(pid) {
            Some((rss_kb, cpu_ms)) => {
                rss_bytes += rss_kb * 1024;
                cpu_time_ms += cpu_ms;
            }
            None => partial = true,
        }
    }
    Some(ProcReading {
        cpu_time_ms,
        rss_bytes,
        peak_rss_bytes: None, // ps has no peak RSS: unknown
        partial,
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn read_process_tree(_root_pid: u32) -> Option<ProcReading> {
    None
}

fn read_host_available_memory() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string("/proc/meminfo").ok()?;
        parse_meminfo_available_kb(&text).map(|kb| kb * 1024)
    }
    #[cfg(target_os = "macos")]
    {
        let output = std::process::Command::new("vm_stat").output().ok()?;
        parse_vm_stat_available(&String::from_utf8_lossy(&output.stdout))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

fn platform_source() -> &'static str {
    if cfg!(target_os = "linux") {
        "procfs"
    } else if cfg!(target_os = "macos") {
        "ps+vm_stat"
    } else {
        "unsupported_platform"
    }
}

/// OS-backed `ResourceMonitor` (macOS + Linux). CPU percent is a
/// delta between successive samples of the same scope, so the
/// first sample honestly reports `cpu_percent: None`. GPU/VRAM
/// sensors are unsupported here and stay `None`/unknown.
#[derive(Default)]
pub struct OsResourceMonitor {
    last_cpu: Mutex<HashMap<String, (u64, Instant)>>,
}

impl OsResourceMonitor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn sample_scope(&self, scope: ResourceScope) -> ResourceSample {
        let sampled_at = now_rfc3339();
        let mut sample = ResourceSample::unknown(scope.clone(), sampled_at, platform_source());
        sample.sampled_at_ms = Some(now_ms());
        match &scope {
            ResourceScope::ServerProcess => {
                self.fill_process(&mut sample, std::process::id());
            }
            ResourceScope::ChildPidTree { root_pid } => {
                self.fill_process(&mut sample, *root_pid);
            }
            ResourceScope::HostSystem => {
                sample.system_available_memory_bytes = read_host_available_memory();
                if sample.system_available_memory_bytes.is_some() {
                    sample.validity = SampleValidity::Valid;
                }
            }
            ResourceScope::Task { .. } | ResourceScope::Gpu { .. } => {
                // No direct sensor: unknown, never fabricated.
            }
        }
        sample
    }

    fn fill_process(&self, sample: &mut ResourceSample, root_pid: u32) {
        let Some(reading) = read_process_tree(root_pid) else {
            return; // unknown validity, all fields None
        };
        sample.cpu_time_ms = Some(reading.cpu_time_ms);
        sample.rss_bytes = Some(reading.rss_bytes);
        sample.peak_rss_bytes = reading.peak_rss_bytes;
        sample.partial_coverage = reading.partial;
        sample.validity = SampleValidity::Valid;
        let key = scope_key(&sample.scope);
        let now = Instant::now();
        let mut last = self.last_cpu.lock().unwrap();
        if let Some((prev_cpu_ms, prev_at)) = last.get(&key) {
            let wall_ms = now.duration_since(*prev_at).as_millis() as f64;
            if wall_ms > 0.0 && reading.cpu_time_ms >= *prev_cpu_ms {
                sample.cpu_percent =
                    Some((reading.cpu_time_ms - prev_cpu_ms) as f64 / wall_ms * 100.0);
            }
        }
        last.insert(key, (reading.cpu_time_ms, now));
    }
}

impl ResourceMonitor for OsResourceMonitor {
    fn sample<'a>(&'a self, scope: ResourceScope) -> BoxFuture<'a, ExecutorResult<ResourceSample>> {
        Box::pin(async move { Ok(self.sample_scope(scope)) })
    }
}

/// Persist one sample under the §11.2 caps: raw rows up to 300 per
/// task, then one-minute rollup buckets. Returns "raw" or
/// "rollup".
pub async fn record_resource_sample(
    pool: &Db,
    sample: &ResourceSample,
    transition_execution_id: Option<&str>,
) -> anyhow::Result<&'static str> {
    if let Some(task_id) = &sample.task_id {
        let count = fetch_one(
            pool,
            "SELECT COUNT(*) AS n FROM resource_samples WHERE task_id = ?",
            &[json!(task_id)],
        )
        .await?
        .and_then(|r| r["n"].as_i64())
        .unwrap_or(0);
        if count as usize >= MAX_RAW_SAMPLES_PER_TASK {
            for point in metric_points(sample) {
                upsert_rollup(pool, BucketKind::Minute, &point).await?;
            }
            return Ok("rollup");
        }
    }
    let root_pid = match &sample.scope {
        ResourceScope::ChildPidTree { root_pid } => Some(*root_pid as i64),
        ResourceScope::ServerProcess => Some(std::process::id() as i64),
        _ => None,
    };
    execute(
        pool,
        "INSERT INTO resource_samples (id, task_id, workflow_run_id, \
         transition_execution_id, process_scope, root_pid, sampled_at, \
         sampled_at_ms, source, validity, partial_coverage, cpu_time_ms, \
         cpu_percent, rss_bytes, peak_rss_bytes, \
         system_available_memory_bytes, gpu_util_percent, \
         vram_used_bytes, vram_available_bytes, model_load_state, \
         created_at) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        &[
            json!(new_id()),
            opt_str(&sample.task_id),
            opt_str(&sample.workflow_run_id),
            opt_str(&transition_execution_id.map(str::to_string)),
            json!(scope_key(&sample.scope).split(':').next().unwrap_or("")),
            root_pid.map(|p| json!(p)).unwrap_or(Value::Null),
            json!(sample.sampled_at),
            json!(sample.sampled_at_ms.unwrap_or_else(now_ms) as i64),
            json!(sample.source),
            json!(match sample.validity {
                SampleValidity::Valid => "valid",
                SampleValidity::Unknown => "unknown",
                SampleValidity::Stale => "stale",
            }),
            json!(if sample.partial_coverage { 1 } else { 0 }),
            opt_i64(sample.cpu_time_ms),
            sample.cpu_percent.map(|v| json!(v)).unwrap_or(Value::Null),
            opt_i64(sample.rss_bytes),
            opt_i64(sample.peak_rss_bytes),
            opt_i64(sample.system_available_memory_bytes),
            sample
                .gpu_util_percent
                .map(|v| json!(v))
                .unwrap_or(Value::Null),
            opt_i64(sample.vram_used_bytes),
            opt_i64(sample.vram_available_bytes),
            opt_str(&sample.model_load_state),
            json!(now_rfc3339()),
        ],
    )
    .await?;
    Ok("raw")
}

async fn upsert_rollup(
    pool: &Db,
    kind: BucketKind,
    point: &raxor_execution::resource::MetricPoint,
) -> anyhow::Result<()> {
    let bucket_start_ms = match kind {
        BucketKind::Minute => point.sampled_at_ms / MINUTE_BUCKET_MS * MINUTE_BUCKET_MS,
        BucketKind::Hour => point.sampled_at_ms / HOUR_BUCKET_MS * HOUR_BUCKET_MS,
        BucketKind::Final => 0,
    };
    let kind_str = match kind {
        BucketKind::Minute => "minute",
        BucketKind::Hour => "hour",
        BucketKind::Final => "final",
    };
    merge_rollup_row(
        pool,
        kind_str,
        bucket_start_ms,
        point.task_id.as_deref(),
        point.workflow_run_id.as_deref(),
        &point.scope_key,
        &point.metric,
        &point.unit,
        1,
        point.sampled_at_ms,
        point.sampled_at_ms,
        point.value,
        point.value,
        point.value,
        point.partial_coverage,
        u64::from(point.validity == SampleValidity::Stale),
        u64::from(point.validity == SampleValidity::Unknown),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn merge_rollup_row(
    pool: &Db,
    kind: &str,
    bucket_start_ms: u64,
    task_id: Option<&str>,
    workflow_run_id: Option<&str>,
    scope: &str,
    metric: &str,
    unit: &str,
    count: u64,
    first_at_ms: u64,
    last_at_ms: u64,
    min_value: f64,
    max_value: f64,
    sum_value: f64,
    partial: bool,
    stale_count: u64,
    unknown_count: u64,
) -> anyhow::Result<()> {
    let existing = fetch_one(
        pool,
        "SELECT * FROM resource_rollups WHERE bucket_kind = ? \
         AND bucket_start_ms = ? AND task_id = ? AND process_scope = ? \
         AND metric = ?",
        &[
            json!(kind),
            json!(bucket_start_ms as i64),
            opt_str(&task_id.map(str::to_string)),
            json!(scope),
            json!(metric),
        ],
    )
    .await?;
    let now = now_rfc3339();
    match existing {
        Some(row) => {
            execute(
                pool,
                "UPDATE resource_rollups SET sample_count = ?, \
                 first_at_ms = ?, last_at_ms = ?, min_value = ?, \
                 max_value = ?, sum_value = ?, partial_coverage = ?, \
                 stale_count = ?, unknown_count = ?, updated_at = ? \
                 WHERE id = ?",
                &[
                    json!(row["sample_count"].as_i64().unwrap_or(0) + count as i64),
                    json!(row["first_at_ms"]
                        .as_i64()
                        .unwrap_or(first_at_ms as i64)
                        .min(first_at_ms as i64)),
                    json!(row["last_at_ms"]
                        .as_i64()
                        .unwrap_or(0)
                        .max(last_at_ms as i64)),
                    json!(row["min_value"]
                        .as_f64()
                        .unwrap_or(min_value)
                        .min(min_value)),
                    json!(row["max_value"]
                        .as_f64()
                        .unwrap_or(max_value)
                        .max(max_value)),
                    json!(row["sum_value"].as_f64().unwrap_or(0.0) + sum_value),
                    json!(if partial || row["partial_coverage"].as_i64() == Some(1) {
                        1
                    } else {
                        0
                    }),
                    json!(row["stale_count"].as_i64().unwrap_or(0) + stale_count as i64),
                    json!(row["unknown_count"].as_i64().unwrap_or(0) + unknown_count as i64),
                    json!(now),
                    row["id"].clone(),
                ],
            )
            .await?;
        }
        None => {
            execute(
                pool,
                "INSERT INTO resource_rollups (id, bucket_kind, \
                 bucket_start_ms, task_id, workflow_run_id, \
                 process_scope, metric, unit, sample_count, \
                 first_at_ms, last_at_ms, min_value, max_value, \
                 sum_value, partial_coverage, stale_count, \
                 unknown_count, created_at, updated_at) \
                 VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                &[
                    json!(new_id()),
                    json!(kind),
                    json!(bucket_start_ms as i64),
                    opt_str(&task_id.map(str::to_string)),
                    opt_str(&workflow_run_id.map(str::to_string)),
                    json!(scope),
                    json!(metric),
                    json!(unit),
                    json!(count as i64),
                    json!(first_at_ms as i64),
                    json!(last_at_ms as i64),
                    json!(min_value),
                    json!(max_value),
                    json!(sum_value),
                    json!(if partial { 1 } else { 0 }),
                    json!(stale_count as i64),
                    json!(unknown_count as i64),
                    json!(now.clone()),
                    json!(now),
                ],
            )
            .await?;
        }
    }
    Ok(())
}

/// Compact rollups per §11.2 retention: minute >24h -> hourly,
/// hourly >30d -> final. Returns buckets compacted.
pub async fn compact_resource_rollups(pool: &Db, now: u64) -> anyhow::Result<u64> {
    let mut compacted = 0u64;
    for (from_kind, to_kind, retention, bucket_ms) in [
        ("minute", "hour", MINUTE_RETENTION_MS, HOUR_BUCKET_MS),
        ("hour", "final", HOURLY_RETENTION_MS, 0),
    ] {
        let rows = fetch_all(
            pool,
            "SELECT * FROM resource_rollups WHERE bucket_kind = ? \
             AND bucket_start_ms < ?",
            &[
                json!(from_kind),
                json!(now.saturating_sub(retention) as i64),
            ],
        )
        .await?;
        for row in rows {
            let start = row["bucket_start_ms"].as_i64().unwrap_or(0).max(0) as u64;
            let target_start = start.checked_div(bucket_ms).map_or(0, |q| q * bucket_ms);
            merge_rollup_row(
                pool,
                to_kind,
                target_start,
                row["task_id"].as_str(),
                row["workflow_run_id"].as_str(),
                row["process_scope"].as_str().unwrap_or(""),
                row["metric"].as_str().unwrap_or(""),
                row["unit"].as_str().unwrap_or(""),
                row["sample_count"].as_i64().unwrap_or(0).max(0) as u64,
                row["first_at_ms"].as_i64().unwrap_or(0).max(0) as u64,
                row["last_at_ms"].as_i64().unwrap_or(0).max(0) as u64,
                row["min_value"].as_f64().unwrap_or(0.0),
                row["max_value"].as_f64().unwrap_or(0.0),
                row["sum_value"].as_f64().unwrap_or(0.0),
                row["partial_coverage"].as_i64() == Some(1),
                row["stale_count"].as_i64().unwrap_or(0).max(0) as u64,
                row["unknown_count"].as_i64().unwrap_or(0).max(0) as u64,
            )
            .await?;
            execute(
                pool,
                "DELETE FROM resource_rollups WHERE id = ?",
                &[row["id"].clone()],
            )
            .await?;
            compacted += 1;
        }
    }
    Ok(compacted)
}

/// Resource summary for a workflow-run snapshot: per-scope peaks
/// and latest values, with unknown sensors named explicitly.
/// Server/host scopes are environment, not task consumption.
pub fn resource_summary_json(samples: &[Value], rollups: &[Value]) -> Value {
    let mut scopes: HashMap<String, Value> = HashMap::new();
    for sample in samples {
        let scope = sample["process_scope"].as_str().unwrap_or("").to_string();
        let entry = scopes.entry(scope.clone()).or_insert_with(|| {
            json!({
                "scope": scope,
                "task_attributable": scope == "child_pid_tree" || scope == "task",
                "samples": 0,
                "peak_rss_bytes": Value::Null,
                "latest_rss_bytes": Value::Null,
                "latest_cpu_percent": Value::Null,
                "latest_system_available_memory_bytes": Value::Null,
                "partial_coverage": false,
                "validity": "unknown",
            })
        });
        entry["samples"] = json!(entry["samples"].as_i64().unwrap_or(0) + 1);
        if let Some(rss) = sample["rss_bytes"].as_i64() {
            entry["latest_rss_bytes"] = json!(rss);
            let peak = entry["peak_rss_bytes"].as_i64().unwrap_or(0).max(rss);
            entry["peak_rss_bytes"] = json!(peak);
        }
        if let Some(peak) = sample["peak_rss_bytes"].as_i64() {
            let current = entry["peak_rss_bytes"].as_i64().unwrap_or(0).max(peak);
            entry["peak_rss_bytes"] = json!(current);
        }
        if sample["cpu_percent"].is_number() {
            entry["latest_cpu_percent"] = sample["cpu_percent"].clone();
        }
        if sample["system_available_memory_bytes"].is_number() {
            entry["latest_system_available_memory_bytes"] =
                sample["system_available_memory_bytes"].clone();
        }
        if sample["partial_coverage"].as_i64() == Some(1) {
            entry["partial_coverage"] = json!(true);
        }
        entry["validity"] = sample["validity"].clone();
    }
    // Rollup peaks can exceed raw peaks after the raw cap.
    for rollup in rollups {
        if rollup["metric"] != "rss_bytes" && rollup["metric"] != "peak_rss_bytes" {
            continue;
        }
        let scope = rollup["process_scope"]
            .as_str()
            .unwrap_or("")
            .split(':')
            .next()
            .unwrap_or("")
            .to_string();
        if let Some(entry) = scopes.get_mut(&scope) {
            if let Some(max) = rollup["max_value"].as_f64() {
                let current = entry["peak_rss_bytes"].as_i64().unwrap_or(0);
                entry["peak_rss_bytes"] = json!(current.max(max as i64));
            }
        }
    }
    let mut scope_list: Vec<Value> = scopes.into_values().collect();
    scope_list.sort_by(|a, b| a["scope"].as_str().cmp(&b["scope"].as_str()));
    json!({
        "scopes": scope_list,
        "raw_samples": samples.len(),
        "rollup_buckets": rollups.len(),
        "gpu": {"validity": "unknown", "gpu_util_percent": Value::Null,
                "vram_used_bytes": Value::Null,
                "note": "no GPU sensor on this host/backend; unknown, not zero"},
    })
}

/// GET /api/v1/resource-monitor?scope=server_process|host_system|
/// child_pid_tree:<pid> — one live sample, scopes explicit.
pub async fn resource_monitor_sample(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    let _ = owner_of(&identity)?;
    let scope = match q.get("scope").map(String::as_str) {
        Some("host_system") => ResourceScope::HostSystem,
        Some(raw) if raw.starts_with("child_pid_tree:") => {
            let pid: u32 = raw["child_pid_tree:".len()..]
                .parse()
                .map_err(|_| err(StatusCode::BAD_REQUEST, "invalid child pid"))?;
            ResourceScope::ChildPidTree { root_pid: pid }
        }
        _ => ResourceScope::ServerProcess,
    };
    let monitor = OsResourceMonitor::new();
    let sample = monitor.sample_scope(scope);
    let _ = st;
    Ok(Json(serde_json::to_value(sample).unwrap_or(json!({}))).into_response())
}

/// POST /api/v1/local-model/preflight — GGUF fit decision over
/// measured inputs (RIGA fit adapted; see `local_model` module).
/// Free RAM is measured when not supplied; free VRAM stays unknown
/// unless the caller measured it — no fit is claimed on unknowns.
pub async fn local_model_preflight(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(mut body): Json<Value>,
) -> ApiResult {
    let _ = owner_of(&identity)?;
    if body.get("safety_margin_bytes").is_none() {
        body["safety_margin_bytes"] = json!(st.cfg.local_model_margin_bytes);
    }
    if body.get("free_ram_bytes").is_none() || body["free_ram_bytes"].is_null() {
        if let Some(available) = read_host_available_memory() {
            body["free_ram_bytes"] = json!(available);
        }
    }
    let request: raxor_execution::local_model::LocalModelPreflightRequest =
        serde_json::from_value(body).map_err(|e| {
            err(
                StatusCode::BAD_REQUEST,
                format!("invalid preflight request: {e}"),
            )
        })?;
    let result = raxor_execution::local_model::preflight(&request);
    Ok(Json(serde_json::to_value(result).unwrap_or(json!({}))).into_response())
}

// ---------- Wave R5: admission persistence + capacity ----------

use raxor_execution::admission::{
    estimate_memory, evaluate, AdmissionDecision, AdmissionOutcome, AdmissionPolicy,
    AdmissionRequest, Capacity, Estimate, QueuePolicy,
};

pub fn outcome_str(outcome: AdmissionOutcome) -> &'static str {
    match outcome {
        AdmissionOutcome::Admit => "admit",
        AdmissionOutcome::Queue => "queue",
        AdmissionOutcome::Reject => "reject",
        AdmissionOutcome::RequireUserDecision => "require_user_decision",
    }
}

/// Live capacity: operator override wins, else measured host
/// available memory; VRAM has no sensor on this backend and stays
/// unknown unless the operator declares it. Active concurrency
/// counts claimed/waiting executions (excluding `exclude_execution`
/// so a transition does not count itself). Memory leases from
/// other admitted executions are subtracted.
pub async fn capacity_snapshot(st: &AppState, exclude_execution: Option<&str>) -> Capacity {
    let (available_memory, source) = match st.cfg.admission_memory_bytes {
        Some(bytes) => (Some(bytes), "operator_override".to_string()),
        None => {
            let host = st.resource_monitor.sample_scope(ResourceScope::HostSystem);
            (
                host.system_available_memory_bytes,
                format!("host_system:{}", host.source),
            )
        }
    };
    let active = fetch_one(
        &st.pool,
        "SELECT COUNT(*) AS n FROM transition_executions \
         WHERE status IN ('claimed', 'waiting_gate') AND id <> ?",
        &[json!(exclude_execution.unwrap_or(""))],
    )
    .await
    .ok()
    .flatten()
    .and_then(|r| r["n"].as_i64())
    .unwrap_or(0)
    .max(0) as u32;
    // Leases: latest admit/overridden decision per other claimed
    // execution reserves its effective memory request.
    let leases = fetch_all(
        &st.pool,
        "SELECT d.transition_execution_id, d.decision_json \
         FROM admission_decisions d \
         JOIN transition_executions e ON e.id = d.transition_execution_id \
         WHERE e.status IN ('claimed', 'waiting_gate') \
           AND e.id <> ? \
           AND (d.outcome = 'admit' OR d.override_by IS NOT NULL)",
        &[json!(exclude_execution.unwrap_or(""))],
    )
    .await
    .unwrap_or_default();
    let mut reserved: u64 = 0;
    let mut seen_executions = std::collections::HashSet::new();
    for row in leases.iter().rev() {
        let decision = &row["decision_json"];
        let execution_key = row["transition_execution_id"]
            .as_str()
            .unwrap_or("")
            .to_string();
        if !seen_executions.insert(execution_key) {
            continue;
        }
        if let Some(bytes) = decision["effective_memory_request_bytes"].as_u64() {
            reserved = reserved.saturating_add(bytes);
        }
    }
    Capacity {
        available_memory_bytes: available_memory.map(|b| b.saturating_sub(reserved)),
        available_vram_bytes: st.cfg.admission_vram_bytes,
        active_concurrency: active,
        sampled_at_ms: Some(now_ms()),
        source,
        stale_after_ms: 10_000,
    }
}

/// Historical peak-RSS samples for a handler class (child pid tree
/// preferred; server scope is environment and not used as task
/// memory). Estimate only at >=20 samples (estimator.v1).
pub async fn estimate_for_handler(st: &AppState, task_class: &str) -> Option<Estimate> {
    let handler_key = task_class.split(':').next().unwrap_or(task_class);
    let rows = fetch_all(
        &st.pool,
        "SELECT s.task_id, MAX(s.rss_bytes) AS peak FROM resource_samples s \
         JOIN tasks t ON t.id = s.task_id \
         JOIN transition_executions e ON e.id = t.transition_execution_id \
         WHERE e.handler_key = ? AND s.process_scope = 'child_pid_tree' \
           AND s.rss_bytes IS NOT NULL \
         GROUP BY s.task_id",
        &[json!(handler_key)],
    )
    .await
    .unwrap_or_default();
    let samples: Vec<u64> = rows
        .iter()
        .filter_map(|r| r["peak"].as_i64())
        .filter(|n| *n > 0)
        .map(|n| n as u64)
        .collect();
    estimate_memory(task_class, &samples)
}

#[allow(clippy::too_many_arguments)]
pub async fn persist_admission_decision(
    pool: &Db,
    owner_id: Option<&str>,
    workflow_run_id: Option<&str>,
    workflow_template_id: Option<&str>,
    transition_key: Option<&str>,
    transition_execution_id: Option<&str>,
    task_id: Option<&str>,
    attempt: Option<i64>,
    decision: &AdmissionDecision,
) -> anyhow::Result<String> {
    // Dedupe queue polling: an identical latest outcome+reasons
    // for the same execution is not re-persisted.
    if let Some(execution_id) = transition_execution_id {
        if let Some(latest) = fetch_one(
            pool,
            "SELECT id, outcome, reasons_json FROM admission_decisions \
             WHERE transition_execution_id = ? ORDER BY created_at DESC, id DESC LIMIT 1",
            &[json!(execution_id)],
        )
        .await?
        {
            let reasons = serde_json::to_value(&decision.reasons).unwrap_or(json!([]));
            if latest["outcome"].as_str() == Some(outcome_str(decision.outcome))
                && latest["reasons_json"] == reasons
            {
                return Ok(latest["id"].as_str().unwrap_or_default().to_string());
            }
        }
    }
    let id = new_id();
    execute(
        pool,
        "INSERT INTO admission_decisions (id, owner_id, workflow_run_id, \
         workflow_template_id, transition_key, transition_execution_id, \
         task_id, attempt, outcome, reasons_json, decision_json, \
         estimator_version, estimator_sample_count, \
         estimator_confidence, overridable, created_at) \
         VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        &[
            json!(id),
            opt_str(&owner_id.map(str::to_string)),
            opt_str(&workflow_run_id.map(str::to_string)),
            opt_str(&workflow_template_id.map(str::to_string)),
            opt_str(&transition_key.map(str::to_string)),
            opt_str(&transition_execution_id.map(str::to_string)),
            opt_str(&task_id.map(str::to_string)),
            attempt.map(|a| json!(a)).unwrap_or(Value::Null),
            json!(outcome_str(decision.outcome)),
            json!(serde_json::to_string(&decision.reasons).unwrap_or_else(|_| "[]".into())),
            json!(serde_json::to_string(decision).unwrap_or_else(|_| "{}".into())),
            opt_str(
                &decision
                    .estimate
                    .as_ref()
                    .map(|e| e.estimator_version.clone()),
            ),
            decision
                .estimate
                .as_ref()
                .map(|e| json!(e.sample_count as i64))
                .unwrap_or(Value::Null),
            decision
                .estimate
                .as_ref()
                .map(|e| json!(e.confidence))
                .unwrap_or(Value::Null),
            json!(if decision.overridable { 1 } else { 0 }),
            json!(now_rfc3339()),
        ],
    )
    .await?;
    Ok(id)
}

/// Evaluate + persist one admission decision with live capacity
/// and the historical estimator.
#[allow(clippy::too_many_arguments)]
pub async fn evaluate_admission(
    st: &AppState,
    owner_id: Option<&str>,
    workflow_run_id: Option<&str>,
    workflow_template_id: Option<&str>,
    transition_key: Option<&str>,
    transition_execution_id: Option<&str>,
    task_id: Option<&str>,
    attempt: Option<i64>,
    request: &AdmissionRequest,
    policy: &AdmissionPolicy,
) -> anyhow::Result<(String, AdmissionDecision)> {
    let capacity = capacity_snapshot(st, transition_execution_id).await;
    let estimate = estimate_for_handler(st, &request.task_class).await;
    let decision = evaluate(request, policy, &capacity, estimate.as_ref(), now_ms());
    let id = persist_admission_decision(
        &st.pool,
        owner_id,
        workflow_run_id,
        workflow_template_id,
        transition_key,
        transition_execution_id,
        task_id,
        attempt,
        &decision,
    )
    .await?;
    Ok((id, decision))
}

/// Map template declarations to admission types.
pub fn admission_request_for(
    transition: &raxor_workflow::template::TemplateTransition,
) -> AdmissionRequest {
    let resources = transition.resources.clone().unwrap_or_default();
    let profile = transition.args["profile_id"].as_str().unwrap_or("default");
    AdmissionRequest {
        task_class: format!("{}:{}", transition.handler_key, profile),
        cpu_class: resources.cpu_class,
        memory_request_bytes: resources.memory_request_bytes,
        memory_limit_bytes: resources.memory_limit_bytes,
        gpu_vram_request_bytes: resources.gpu_vram_request_bytes,
        gpu_vram_limit_bytes: resources.gpu_vram_limit_bytes,
        provider_id: resources
            .provider_id
            .or_else(|| transition.args["provider_id"].as_str().map(str::to_string)),
        model: resources
            .model
            .or_else(|| transition.args["model"].as_str().map(str::to_string)),
        concurrency_limit: resources.concurrency_limit,
        timeout_ms: transition.timeout_ms,
        priority: resources.priority,
        queue_policy: match resources.queue_policy.as_deref() {
            Some("reject") => QueuePolicy::Reject,
            Some("require_user_decision") => QueuePolicy::RequireUserDecision,
            _ => QueuePolicy::Queue,
        },
    }
}

pub fn admission_policy_for(
    def: &raxor_workflow::template::TemplateDefinition,
    allow_unknown_override: bool,
) -> AdmissionPolicy {
    let policy = def.resource_policy.clone().unwrap_or_default();
    AdmissionPolicy {
        hard_memory_limit_bytes: policy.hard_memory_limit_bytes,
        hard_vram_limit_bytes: policy.hard_vram_limit_bytes,
        max_concurrency: policy.max_concurrency,
        allow_queue: policy.allow_queue,
        require_known_telemetry: policy.require_known_telemetry && !allow_unknown_override,
        allowed_providers: policy.allowed_providers,
        allowed_models: policy.allowed_models,
    }
}

#[cfg(test)]
mod monitor_tests {
    use super::*;

    #[test]
    fn proc_stat_with_spaces_and_parens_in_comm() {
        let text = "1234 (my (agent) proc) S 1000 1234 1234 0 -1 4194304 \
                    100 0 0 0 50 30 0 0 20 0 4 0 999 1000000 250";
        let stat = parse_proc_stat(text).unwrap();
        assert_eq!(stat.pid, 1234);
        assert_eq!(stat.ppid, 1000);
        assert_eq!(stat.cpu_ticks, 80);
        assert_eq!(stat.rss_pages, 250);
    }

    #[test]
    fn proc_status_and_meminfo_parse() {
        let status = "Name:\tagent\nVmRSS:\t  12345 kB\nVmHWM:\t  23456 kB\n";
        assert_eq!(parse_proc_status_kb(status, "VmRSS"), Some(12345));
        assert_eq!(parse_proc_status_kb(status, "VmHWM"), Some(23456));
        assert_eq!(parse_proc_status_kb(status, "VmSwap"), None);
        assert_eq!(
            parse_meminfo_available_kb("MemTotal: 100 kB\nMemAvailable: 42 kB\n"),
            Some(42)
        );
    }

    #[test]
    fn pid_tree_collects_descendants_only() {
        let table = vec![(1, 0), (10, 1), (11, 10), (12, 11), (20, 1)];
        let mut tree = pid_tree(10, &table);
        tree.sort_unstable();
        assert_eq!(tree, vec![10, 11, 12]);
    }

    #[test]
    fn ps_and_vm_stat_parse() {
        let (pid, ppid, rss_kb, cpu_ms) =
            parse_ps_line("  4321     1  123456   1:02:03.50").unwrap();
        assert_eq!((pid, ppid, rss_kb), (4321, 1, 123456));
        assert_eq!(cpu_ms, 3_723_500);
        assert_eq!(parse_ps_time_ms("02:03"), Some(123_000));
        assert_eq!(parse_ps_time_ms("1-00:00:01"), Some(86_401_000));
        let vm = "Mach Virtual Memory Statistics: (page size of 16384 bytes)\n\
                  Pages free:                               1000.\n\
                  Pages inactive:                           2000.\n\
                  Pages speculative:                         500.\n";
        assert_eq!(parse_vm_stat_available(vm), Some(3500 * 16384));
    }

    #[test]
    fn server_scope_sample_is_real_and_gpu_unknown() {
        let monitor = OsResourceMonitor::new();
        let sample = monitor.sample_scope(ResourceScope::ServerProcess);
        if cfg!(any(target_os = "linux", target_os = "macos")) {
            assert_eq!(sample.validity, SampleValidity::Valid);
            assert!(sample.rss_bytes.unwrap_or(0) > 0);
            assert!(sample.cpu_time_ms.is_some());
            // First sample: no delta yet, percent unknown not zero.
            assert_eq!(sample.cpu_percent, None);
        }
        assert_eq!(sample.gpu_util_percent, None);
        assert_eq!(sample.vram_used_bytes, None);
        let host = monitor.sample_scope(ResourceScope::HostSystem);
        assert_eq!(host.rss_bytes, None);
        if cfg!(any(target_os = "linux", target_os = "macos")) {
            assert!(host.system_available_memory_bytes.unwrap_or(0) > 0);
        }
        // Dead pid: unknown, never zero RSS.
        let dead = monitor.sample_scope(ResourceScope::ChildPidTree {
            root_pid: u32::MAX - 1,
        });
        assert_eq!(dead.validity, SampleValidity::Unknown);
        assert_eq!(dead.rss_bytes, None);
    }
}
