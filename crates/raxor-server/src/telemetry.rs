//! Measurement persistence + APIs (WORKFLOW-ADR Waves R3–R5):
//! usage accounting, task timing, resource samples, admission
//! decisions. Pure aggregation/decision logic lives in
//! `raxor-execution` (`usage` / `timing` / `resource` /
//! `admission`); this module owns SQL, OS sampling,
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

// ---------- task metrics: leaf -> workflow -> conversation -> goal ----------

use raxor_workflow::rsi::{
    classify_task_kind, hierarchical_rollup, normalize_task_kind, provider_stats, TaskMetric,
};

fn metric_opt_i64(v: Option<u64>) -> Value {
    v.map(|n| json!(n as i64)).unwrap_or(Value::Null)
}

/// Persist one leaf metric idempotently (id = idempotency key).
pub async fn record_task_metric(
    pool: &Db,
    owner_id: Option<&str>,
    metric: TaskMetric,
) -> anyhow::Result<bool> {
    let mut metric = metric;
    if metric.observed_at_unix.is_none() {
        metric.observed_at_unix = Some(now_unix());
    }
    let m = metric.normalized();
    let rows = execute(
        pool,
        "INSERT INTO task_metrics (id, owner_id, parent_task_id, task_id, \
         workflow_run_id, conversation_id, goal_id, handler_key, \
         contract_hash, task_kind, provider_kind, provider_id, \
         profile_id, model, status, duration_ms, queue_wait_ms, \
         approval_wait_ms, input_tokens, output_tokens, cached_tokens, \
         cost_amount, cost_currency, quota_used, quota_remaining, \
         quota_limit, quota_unit, quality_score, qa_passed, retries, \
         errors, error_class, cpu_ms, peak_rss_bytes, gpu_ms, \
         vram_peak_bytes, started_at, completed_at, created_at, \
         dimensions_json, bucket_key, observed_at_unix, task_specific_json) \
         VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) \
         ON CONFLICT(id) DO NOTHING",
        &[
            json!(m.id),
            opt_str(&owner_id.map(str::to_string)),
            opt_str(&m.parent_task_id),
            opt_str(&m.task_id),
            opt_str(&m.workflow_run_id),
            opt_str(&m.conversation_id),
            opt_str(&m.goal_id),
            opt_str(&m.handler_key),
            opt_str(&m.contract_hash),
            json!(m.task_kind),
            json!(m.provider_kind),
            opt_str(&m.provider_id),
            opt_str(&m.profile_id),
            opt_str(&m.model),
            json!(m.status),
            metric_opt_i64(m.duration_ms),
            metric_opt_i64(m.queue_wait_ms),
            metric_opt_i64(m.approval_wait_ms),
            metric_opt_i64(m.input_tokens),
            metric_opt_i64(m.output_tokens),
            metric_opt_i64(m.cached_tokens),
            m.cost_amount.map(|c| json!(c)).unwrap_or(Value::Null),
            opt_str(&m.cost_currency),
            m.quota_used.map(|c| json!(c)).unwrap_or(Value::Null),
            m.quota_remaining.map(|c| json!(c)).unwrap_or(Value::Null),
            m.quota_limit.map(|c| json!(c)).unwrap_or(Value::Null),
            opt_str(&m.quota_unit),
            m.quality_score.map(|c| json!(c)).unwrap_or(Value::Null),
            m.qa_passed
                .map(|b| json!(if b { 1 } else { 0 }))
                .unwrap_or(Value::Null),
            json!(m.retries as i64),
            json!(m.errors as i64),
            opt_str(&m.error_class),
            metric_opt_i64(m.cpu_ms),
            metric_opt_i64(m.peak_rss_bytes),
            metric_opt_i64(m.gpu_ms),
            metric_opt_i64(m.vram_peak_bytes),
            opt_str(&m.started_at),
            opt_str(&m.completed_at),
            json!(now_rfc3339()),
            opt_str(&m.dimensions.as_ref().map(|d| serde_json::to_string(d).unwrap_or_default())),
            opt_str(&m.bucket_key),
            m.observed_at_unix.map(|t| json!(t)).unwrap_or(Value::Null),
            opt_str(&m.task_specific.as_ref()
                .map(|t| serde_json::to_string(t).unwrap_or_default())),
        ],
    )
    .await?;
    Ok(rows > 0)
}

pub fn row_to_task_metric(row: &Value) -> TaskMetric {
    let s = |k: &str| row[k].as_str().map(str::to_string);
    let u = |k: &str| row[k].as_i64().filter(|n| *n >= 0).map(|n| n as u64);
    TaskMetric {
        schema: raxor_workflow::rsi::TASK_METRIC_SCHEMA.into(),
        id: s("id").unwrap_or_default(),
        parent_task_id: s("parent_task_id"),
        task_id: s("task_id"),
        workflow_run_id: s("workflow_run_id"),
        conversation_id: s("conversation_id"),
        goal_id: s("goal_id"),
        handler_key: s("handler_key"),
        contract_hash: s("contract_hash"),
        task_kind: s("task_kind").unwrap_or_else(|| "general".into()),
        provider_kind: s("provider_kind").unwrap_or_else(|| "handler".into()),
        provider_id: s("provider_id"),
        profile_id: s("profile_id"),
        model: s("model"),
        status: s("status").unwrap_or_else(|| "unknown".into()),
        duration_ms: u("duration_ms"),
        queue_wait_ms: u("queue_wait_ms"),
        approval_wait_ms: u("approval_wait_ms"),
        input_tokens: u("input_tokens"),
        output_tokens: u("output_tokens"),
        cached_tokens: u("cached_tokens"),
        cost_amount: row["cost_amount"].as_f64(),
        cost_currency: s("cost_currency"),
        quota_used: row["quota_used"].as_f64(),
        quota_remaining: row["quota_remaining"].as_f64(),
        quota_limit: row["quota_limit"].as_f64(),
        quota_unit: s("quota_unit"),
        quality_score: row["quality_score"].as_f64(),
        qa_passed: row["qa_passed"].as_i64().map(|n| n != 0),
        retries: u("retries").unwrap_or(0),
        errors: u("errors").unwrap_or(0),
        error_class: s("error_class"),
        cpu_ms: u("cpu_ms"),
        peak_rss_bytes: u("peak_rss_bytes"),
        gpu_ms: u("gpu_ms"),
        vram_peak_bytes: u("vram_peak_bytes"),
        started_at: s("started_at"),
        completed_at: s("completed_at"),
        dimensions: s("dimensions_json").and_then(|t| serde_json::from_str(&t).ok()),
        bucket_key: s("bucket_key"),
        observed_at_unix: row["observed_at_unix"].as_i64(),
        task_specific: serde_json::from_value(row["task_specific_json"].clone()).ok(),
    }
}

const METRIC_FILTERS: [&str; 9] = [
    "task_id",
    "workflow_run_id",
    "conversation_id",
    "goal_id",
    "task_kind",
    "provider_id",
    "provider_kind",
    "handler_key",
    "bucket_key",
];

pub async fn fetch_task_metrics(
    pool: &Db,
    owner_id: &str,
    filters: &HashMap<String, String>,
) -> anyhow::Result<(Vec<TaskMetric>, bool)> {
    let mut sql =
        "SELECT * FROM task_metrics WHERE (owner_id = ? OR owner_id IS NULL OR owner_id = 'local')"
            .to_string();
    let mut binds = vec![json!(owner_id)];
    for key in METRIC_FILTERS {
        if let Some(value) = filters.get(key) {
            sql.push_str(&format!(" AND {key} = ?"));
            binds.push(json!(value));
        }
    }
    sql.push_str(" ORDER BY created_at, id LIMIT 10001");
    let rows = fetch_all(pool, &sql, &binds).await?;
    let truncated = rows.len() > 10_000;
    Ok((
        rows.iter().take(10_000).map(row_to_task_metric).collect(),
        truncated,
    ))
}

/// POST /api/v1/task-metrics — handler/delegate contract endpoint.
/// Body is a TaskMetric (schema raxor.task-metric.v1); id is the
/// idempotency key. Unknown fields stay null, never zero.
pub async fn post_task_metric(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(body): Json<Value>,
) -> ApiResult {
    let owner_id = owner_of(&identity)?;
    let metric: TaskMetric = serde_json::from_value(body)
        .map_err(|e| err(StatusCode::BAD_REQUEST, format!("invalid task metric: {e}")))?;
    if metric.id.is_empty() || metric.id.len() > 256 {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "id is required (max 256 chars)",
        ));
    }
    if !matches!(
        metric.status.as_str(),
        "completed" | "failed" | "cancelled" | "unknown"
    ) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "status must be completed|failed|cancelled|unknown",
        ));
    }
    let recorded = record_task_metric(&st.pool, Some(&owner_id), metric.clone()).await?;
    Ok(Json(json!({
        "outcome": if recorded { "recorded" } else { "duplicate" },
        "metric": metric.normalized(),
    }))
    .into_response())
}

/// GET /api/v1/task-metrics?workflow_run_id=&conversation_id=&goal_id=
///   &task_kind=&provider_id=&handler_key=
/// Leaf rows + hierarchical rollup + Beta/UCB provider stats.
pub async fn list_task_metrics(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    let owner_id = owner_of(&identity)?;
    let (metrics, truncated) = fetch_task_metrics(&st.pool, &owner_id, &q).await?;
    Ok(Json(json!({
        "schema": raxor_workflow::rsi::TASK_METRIC_SCHEMA,
        "items": metrics,
        "truncated": truncated,
        "rollup": hierarchical_rollup(&metrics),
        "provider_stats": provider_stats(&metrics),
        "bucket_provider_stats": bucket_provider_stats(&metrics),
        "task_type_stats": task_type_stats(&metrics, now_unix(), 30.0),
        "learned_overrides": learned_overrides(&metrics, now_unix(), 30.0),
        "taxonomy": {
            "schema": raxor_workflow::rsi::TAXONOMY_SCHEMA,
            "modalities": raxor_workflow::rsi::MODALITIES,
            "operations": raxor_workflow::rsi::OPERATIONS,
            "size_buckets": raxor_workflow::rsi::SIZE_BUCKETS,
            "quality_tiers": raxor_workflow::rsi::QUALITY_TIERS,
            "latency_tiers": raxor_workflow::rsi::LATENCY_TIERS,
        },
    }))
    .into_response())
}

/// Provider stats for routing decisions (all owners' local rows
/// included, same visibility rule as the API).
pub async fn routing_stats(pool: &Db) -> Vec<raxor_workflow::rsi::ProviderStats> {
    let rows = fetch_all(
        pool,
        "SELECT * FROM task_metrics ORDER BY created_at DESC LIMIT 10000",
        &[],
    )
    .await
    .unwrap_or_default();
    let metrics: Vec<TaskMetric> = rows.iter().map(row_to_task_metric).collect();
    provider_stats(&metrics)
}

/// Record the leaf metric for a settled workflow transition.
/// Server-measured timing/usage/resource fields are the base;
/// a handler may augment via output `_raxor_metrics` (task_kind,
/// provider_id/model, tokens, cost, quota, quality_score,
/// qa_passed, retries, errors, cpu/gpu/resource) — the handler
/// contract. Handler values never override identity/timing.
#[allow(clippy::too_many_arguments)]
pub async fn record_workflow_leaf_metric(
    st: &AppState,
    run_id: &str,
    execution_id: &str,
    task_id: &str,
    handler_key: &str,
    attempt: i64,
    status: &str,
    output: Option<&Value>,
    error_class: Option<&str>,
) {
    let run = fetch_one(
        &st.pool,
        "SELECT owner_id, conversation_id, params_json FROM workflow_runs WHERE id = ?",
        &[json!(run_id)],
    )
    .await
    .ok()
    .flatten();
    let exec = fetch_one(
        &st.pool,
        "SELECT execution_elapsed_ms, total_elapsed_ms, queue_wait_ms, \
         approval_wait_ms, started_at, completed_at FROM transition_executions \
         WHERE id = ?",
        &[json!(execution_id)],
    )
    .await
    .ok()
    .flatten();
    let usage = fetch_one(
        &st.pool,
        "SELECT provider_id, model, \
         SUM(input_tokens) AS input_tokens, SUM(output_tokens) AS output_tokens, \
         SUM(cached_tokens) AS cached_tokens, SUM(cost_amount) AS cost_amount, \
         MAX(cost_currency) AS cost_currency FROM usage_records \
         WHERE task_id = ? AND semantics = 'delta'",
        &[json!(task_id)],
    )
    .await
    .ok()
    .flatten();
    let resource = fetch_one(
        &st.pool,
        "SELECT MAX(cpu_time_ms) AS cpu_ms, MAX(peak_rss_bytes) AS peak_rss_bytes, \
         MAX(vram_used_bytes) AS vram_peak_bytes FROM resource_samples \
         WHERE task_id = ?",
        &[json!(task_id)],
    )
    .await
    .ok()
    .flatten();
    let declared = output
        .map(|o| o["_raxor_metrics"].clone())
        .unwrap_or(Value::Null);
    let d_str = |k: &str| declared[k].as_str().map(str::to_string);
    let d_u64 = |k: &str| declared[k].as_u64();
    let d_f64 = |k: &str| declared[k].as_f64();
    let u = |row: &Option<Value>, k: &str| {
        row.as_ref()
            .and_then(|r| r[k].as_i64())
            .filter(|n| *n >= 0)
            .map(|n| n as u64)
    };
    let mut route = output
        .map(|o| o["_raxor_route"].clone())
        .unwrap_or(Value::Null);
    if route.is_null() {
        // Auto-routing evidence persisted on the task row.
        if let Ok(Some(task_row)) = fetch_one(
            &st.pool,
            "SELECT input_json FROM tasks WHERE id = ?",
            &[json!(task_id)],
        )
        .await
        {
            route = task_row["input_json"]["_raxor_route"].clone();
        }
    }
    let task_kind = d_str("task_kind")
        .or_else(|| route["task_kind"].as_str().map(str::to_string))
        .map(|k| normalize_task_kind(&k))
        .unwrap_or_else(|| {
            // Infer from handler key + declared instruction kind.
            let hint = format!(
                "{} {}",
                handler_key,
                output
                    .and_then(|o| o["task_kind"].as_str())
                    .unwrap_or_default()
            );
            if handler_key.contains("extract") {
                "extraction".into()
            } else if handler_key.contains("script") || handler_key.contains("commentary") {
                "script".into()
            } else if handler_key.contains("media")
                || handler_key.contains("tts")
                || handler_key.contains("video")
            {
                classify_task_kind(&hint).into()
            } else if matches!(handler_key, "raxor.agent_task" | "raxor.subagent_dispatch") {
                output
                    .and_then(|o| o["_raxor_route"]["task_kind"].as_str())
                    .map(normalize_task_kind)
                    .unwrap_or_else(|| "general".into())
            } else {
                "handler".into()
            }
        });
    let provider_kind = d_str("provider_kind")
        .or_else(|| route["provider_kind"].as_str().map(str::to_string))
        .unwrap_or_else(|| match handler_key {
            "raxor.agent_task" | "raxor.subagent_dispatch" => "acp".into(),
            _ => "handler".into(),
        });
    let metric = TaskMetric {
        schema: raxor_workflow::rsi::TASK_METRIC_SCHEMA.into(),
        id: format!("transition:{execution_id}"),
        parent_task_id: None,
        task_id: Some(task_id.to_string()),
        workflow_run_id: Some(run_id.to_string()),
        conversation_id: run
            .as_ref()
            .and_then(|r| r["conversation_id"].as_str().map(str::to_string)),
        goal_id: d_str("goal_id")
            .or_else(|| route["goal_id"].as_str().map(str::to_string))
            .or_else(|| {
                run.as_ref()
                    .and_then(|r| r["params_json"]["goal_id"].as_str().map(str::to_string))
            }),
        handler_key: Some(handler_key.to_string()),
        contract_hash: d_str("contract_hash"),
        task_kind,
        provider_kind,
        provider_id: d_str("provider_id")
            .or_else(|| route["provider_id"].as_str().map(str::to_string))
            .or_else(|| {
                usage
                    .as_ref()
                    .and_then(|r| r["provider_id"].as_str().map(str::to_string))
            })
            .or_else(|| Some(handler_key.to_string())),
        profile_id: d_str("profile_id")
            .or_else(|| route["profile_id"].as_str().map(str::to_string)),
        model: d_str("model").or_else(|| {
            usage
                .as_ref()
                .and_then(|r| r["model"].as_str().map(str::to_string))
        }),
        status: status.to_string(),
        duration_ms: u(&exec, "execution_elapsed_ms").or_else(|| u(&exec, "total_elapsed_ms")),
        queue_wait_ms: u(&exec, "queue_wait_ms"),
        approval_wait_ms: u(&exec, "approval_wait_ms"),
        input_tokens: d_u64("input_tokens").or_else(|| u(&usage, "input_tokens")),
        output_tokens: d_u64("output_tokens").or_else(|| u(&usage, "output_tokens")),
        cached_tokens: d_u64("cached_tokens").or_else(|| u(&usage, "cached_tokens")),
        cost_amount: d_f64("cost_amount")
            .or_else(|| usage.as_ref().and_then(|r| r["cost_amount"].as_f64())),
        cost_currency: d_str("cost_currency").or_else(|| {
            usage
                .as_ref()
                .and_then(|r| r["cost_currency"].as_str().map(str::to_string))
        }),
        quota_used: d_f64("quota_used"),
        quota_remaining: d_f64("quota_remaining"),
        quota_limit: d_f64("quota_limit"),
        quota_unit: d_str("quota_unit"),
        quality_score: d_f64("quality_score"),
        qa_passed: declared["qa_passed"].as_bool(),
        retries: d_u64("retries").unwrap_or_else(|| (attempt - 1).max(0) as u64),
        errors: d_u64("errors").unwrap_or(if status == "failed" { 1 } else { 0 }),
        error_class: error_class.map(str::to_string),
        cpu_ms: d_u64("cpu_ms").or_else(|| u(&resource, "cpu_ms")),
        peak_rss_bytes: d_u64("peak_rss_bytes").or_else(|| u(&resource, "peak_rss_bytes")),
        gpu_ms: d_u64("gpu_ms"),
        vram_peak_bytes: d_u64("vram_peak_bytes").or_else(|| u(&resource, "vram_peak_bytes")),
        dimensions: serde_json::from_value(declared["dimensions"].clone())
            .ok()
            .or_else(|| serde_json::from_value(route["dimensions"].clone()).ok()),
        bucket_key: d_str("bucket_key")
            .or_else(|| route["bucket_key"].as_str().map(str::to_string)),
        observed_at_unix: Some(now_unix()),
        task_specific: serde_json::from_value(declared["task_specific"].clone()).ok(),
        started_at: exec
            .as_ref()
            .and_then(|r| r["started_at"].as_str().map(str::to_string)),
        completed_at: exec
            .as_ref()
            .and_then(|r| r["completed_at"].as_str().map(str::to_string)),
    };
    let owner = run
        .as_ref()
        .and_then(|r| r["owner_id"].as_str().map(str::to_string));
    let _ = record_task_metric(&st.pool, owner.as_deref(), metric).await;
}

// ---------- routing policy / assignment table ----------

use raxor_workflow::rsi::{
    assignment_seed_dimensions, bucket_provider_stats, classify_dimensions, learned_overrides,
    parse_bucket_key, resolve_route, rollup, task_type_stats, RouteDecision, RoutingPolicy,
    RoutingRule, TaskDimensions,
};

pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Policy precedence: owner DB row > config file
/// (RAXOR_ROUTING_POLICY_PATH or <lake>/routing-policy.json) >
/// built-in defaults. Partial documents fill from defaults.
pub async fn load_routing_policy(st: &AppState, owner_id: Option<&str>) -> RoutingPolicy {
    if let Some(owner) = owner_id {
        if let Ok(Some(row)) = fetch_one(
            &st.pool,
            "SELECT policy_json FROM routing_policy WHERE id = ?",
            &[json!(owner)],
        )
        .await
        {
            // *_json columns arrive already expanded to Value.
            if let Ok(p) = serde_json::from_value::<RoutingPolicy>(row["policy_json"].clone()) {
                {
                    return p.with_defaults();
                }
            }
        }
    }
    let path = std::env::var("RAXOR_ROUTING_POLICY_PATH")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| st.cfg.lake_dir.join("routing-policy.json"));
    if let Ok(text) = std::fs::read_to_string(&path) {
        if let Ok(p) = serde_json::from_str::<RoutingPolicy>(&text) {
            return p.with_defaults();
        }
    }
    RoutingPolicy::default()
}

pub async fn save_routing_policy(
    st: &AppState,
    owner_id: &str,
    policy: &RoutingPolicy,
) -> anyhow::Result<()> {
    execute(
        &st.pool,
        "INSERT INTO routing_policy (id, owner_id, policy_json, updated_at) \
         VALUES (?,?,?,?) ON CONFLICT(id) DO UPDATE SET \
         policy_json = excluded.policy_json, updated_at = excluded.updated_at",
        &[
            json!(owner_id),
            json!(owner_id),
            json!(serde_json::to_string(policy)?),
            json!(now_rfc3339()),
        ],
    )
    .await?;
    Ok(())
}

async fn all_metrics(pool: &Db) -> Vec<TaskMetric> {
    let rows = fetch_all(
        pool,
        "SELECT * FROM task_metrics ORDER BY created_at DESC LIMIT 10000",
        &[],
    )
    .await
    .unwrap_or_default();
    rows.iter().map(row_to_task_metric).collect()
}

/// Discovered assignable providers: ACP presets/registered
/// (measured availability), local LLM profiles + their models,
/// media-local. Capability registry rows annotate limits;
/// unknown throughput/context stay null.
pub async fn discovered_providers(st: &AppState, policy: &RoutingPolicy) -> Value {
    let available = crate::acp_proxy::available_acp_providers(st).await;
    let cooled = crate::rsi::cooled_profiles();
    let mut out: Vec<Value> = Vec::new();
    for cap in &policy.capabilities {
        out.push(json!({
            "provider_id": cap.provider_id, "provider_kind": cap.provider_kind,
            "model": cap.model, "modalities": cap.modalities,
            "operations": cap.operations, "languages": cap.languages,
            "max_context_tokens": cap.max_context_tokens,
            "max_output_tokens": cap.max_output_tokens,
            "throughput_tok_s": cap.throughput_tok_s,
            "quality_tier": cap.quality_tier, "latency_tier": cap.latency_tier,
            "local_only": cap.local_only, "enabled": cap.enabled,
            "available": if cap.provider_kind == "acp" {
                available.contains(&cap.provider_id)
            } else { cap.enabled },
            "quota_cooled": cooled.contains(&cap.provider_id),
            "source": "capability_registry",
        }));
    }
    // Available ACP presets not in the capability registry
    // (measured CLI presence; limits unknown, not invented).
    for id in &available {
        if !out.iter().any(|p| p["provider_id"] == id.as_str()) {
            out.push(json!({
                "provider_id": id, "provider_kind": "acp",
                "model": Value::Null, "modalities": ["text_to_text"],
                "enabled": true, "available": true,
                "quota_cooled": cooled.contains(id),
                "source": "discovered_acp",
            }));
        }
    }
    // Registered ACP agents not in the registry yet.
    if let Ok(rows) = fetch_all(
        &st.pool,
        "SELECT id, name, command, enabled, endpoint_ref FROM agents ORDER BY id",
        &[],
    )
    .await
    {
        for row in rows {
            let id = row["id"].as_str().unwrap_or_default();
            if id.is_empty() || out.iter().any(|p| p["provider_id"] == id) {
                continue;
            }
            out.push(json!({
                "provider_id": id, "provider_kind": "acp", "model": Value::Null,
                "name": row["name"], "command": row["command"],
                "remote_endpoint": row["endpoint_ref"],
                "modalities": ["text_to_text"], "enabled": row["enabled"].as_i64() != Some(0),
                "available": available.iter().any(|a| a == id),
                "quota_cooled": cooled.iter().any(|c| c == id),
                "source": "registered_agent",
            }));
        }
    }
    // Local models from configured LLM profiles (discovery of
    // record; live upstream /v1/models stays the proxy's job).
    if let Ok(rows) = fetch_all(
        &st.pool,
        "SELECT id, executor_kind, agent_id, llm_model FROM profiles \
         WHERE revision = (SELECT MAX(revision) FROM profiles p2 WHERE p2.id = profiles.id) \
         AND status = 'active' ORDER BY id",
        &[],
    )
    .await
    {
        for row in rows {
            out.push(json!({
                "provider_id": row["agent_id"].as_str().unwrap_or_else(|| row["id"].as_str().unwrap_or("")),
                "profile_id": row["id"], "provider_kind": row["executor_kind"],
                "model": row["llm_model"],
                "available": true, "enabled": true,
                "source": "profile",
            }));
        }
    }
    json!(out)
}

/// Assignment rows: seed taxonomy examples + every observed
/// bucket, each resolved against policy/capabilities/evidence
/// with its bucket metrics (latency/quality/cost/coverage).
pub async fn assignment_payload(st: &AppState, owner_id: &str) -> Value {
    let policy = load_routing_policy(st, Some(owner_id)).await;
    let metrics = all_metrics(&st.pool).await;
    let available = crate::acp_proxy::available_acp_providers(st).await;
    let now = now_unix();
    let mut dims_list = assignment_seed_dimensions();
    let mut seen: Vec<String> = dims_list.iter().map(|d| d.bucket_key()).collect();
    for m in &metrics {
        let key = m.effective_bucket_key();
        if !seen.contains(&key) {
            if let Some(d) = m.dimensions.clone().or_else(|| parse_bucket_key(&key)) {
                seen.push(key);
                dims_list.push(d);
            }
        }
    }
    let type_stats = task_type_stats(&metrics, now, policy.learned_half_life_days);
    let assignments: Vec<Value> = dims_list
        .iter()
        .map(|dims| {
            let decision = resolve_route(dims, &policy, &available, &metrics, now);
            let bucket_metrics: Vec<TaskMetric> = metrics
                .iter()
                .filter(|m| m.effective_bucket_key() == decision.bucket_key)
                .cloned()
                .collect();
            let r = rollup("bucket", &decision.bucket_key, &bucket_metrics);
            let best = decision
                .learned
                .iter()
                .max_by(|a, b| {
                    a.beta_mean
                        .partial_cmp(&b.beta_mean)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .cloned();
            let model = policy
                .capabilities
                .iter()
                .find(|c| Some(&c.provider_id) == decision.provider_id.as_ref())
                .and_then(|c| c.model.clone());
            let mut spark: Vec<Value> = bucket_metrics
                .iter()
                .rev()
                .take(24)
                .map(|m| {
                    json!({"duration_ms": m.duration_ms,
                    "quality": m.quality_score, "status": m.status,
                    "provider_id": m.provider_id,
                    "observed_at_unix": m.observed_at_unix})
                })
                .collect();
            spark.reverse();
            let provider_stats: Vec<Value> = type_stats
                .iter()
                .filter(|s| s.bucket_key == decision.bucket_key)
                .map(|s| json!(s))
                .collect();
            let priority_fallback: Vec<Value> = type_stats
                .iter()
                .filter(|s| s.bucket_key == decision.bucket_key)
                .map(|s| {
                    json!({"rank": s.priority_rank,
                    "provider_id": s.provider_id, "model": s.model,
                    "utility": s.utility, "pareto_optimal": s.pareto_optimal,
                    "confidence": s.confidence})
                })
                .collect();
            json!({
                "bucket_key": decision.bucket_key,
                "provider_stats": provider_stats,
                "priority_fallback": priority_fallback,
                "sparkline": spark,
                "dimensions": decision.dimensions,
                "target": decision.target,
                "provider_id": decision.provider_id,
                "model": model,
                "matched_rule": decision.matched_rule,
                "rule_source": decision.rule_source,
                "decided_by": decision.decided_by,
                "reason": decision.reason,
                "evidence": decision.evidence,
                "eligible_providers": decision.eligible_providers,
                "excluded": decision.excluded,
                "learned": decision.learned,
                "confidence": best.as_ref().map(|b| b.confidence),
                "evidence_samples": best.as_ref().map(|b| b.samples),
                "effective_samples": best.as_ref().map(|b| b.effective_samples),
                "metrics": {
                    "leaves": r.leaves, "completed": r.completed, "failed": r.failed,
                    "mean_duration_ms": if r.duration_reported > 0 {
                        json!(r.duration_ms.unwrap_or(0) as f64 / r.duration_reported as f64)
                    } else { Value::Null },
                    "duration_reported": r.duration_reported,
                    "quality_mean": r.quality_mean, "quality_reported": r.quality_reported,
                    "cost_by_currency": r.cost_by_currency,
                    "quota_used_by_unit": r.quota_used_by_unit,
                    "input_tokens": r.input_tokens, "output_tokens": r.output_tokens,
                    "providers": r.providers, "models": r.models,
                },
            })
        })
        .collect();
    json!({
        "schema": raxor_workflow::rsi::ROUTING_POLICY_SCHEMA,
        "taxonomy_schema": raxor_workflow::rsi::TAXONOMY_SCHEMA,
        "policy": policy,
        "assignments": assignments,
        "discovered": discovered_providers(st, &policy).await,
        "available_acp": available,
        "learned_overrides": learned_overrides(&metrics, now, policy.learned_half_life_days),
    })
}

/// GET /api/v1/routing-policy — assignment table payload.
pub async fn get_routing_policy(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
) -> ApiResult {
    let owner_id = owner_of(&identity)?;
    Ok(Json(assignment_payload(&st, &owner_id).await).into_response())
}

/// PUT /api/v1/routing-policy — replace the editable policy
/// document (rules/capabilities/thresholds). Validated, then
/// persisted per owner; defaults fill empty sections.
pub async fn put_routing_policy(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(body): Json<Value>,
) -> ApiResult {
    let owner_id = owner_of(&identity)?;
    let doc = body.get("policy").cloned().unwrap_or(body);
    let policy: RoutingPolicy = serde_json::from_value(doc).map_err(|e| {
        err(
            StatusCode::BAD_REQUEST,
            format!("invalid routing policy: {e}"),
        )
    })?;
    for rule in &policy.rules {
        if rule.id.is_empty() || !matches!(rule.target.as_str(), "acp" | "local") {
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!("rule {:?}: id required, target acp|local", rule.id),
            ));
        }
    }
    let policy = policy.with_defaults();
    save_routing_policy(&st, &owner_id, &policy)
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(assignment_payload(&st, &owner_id).await).into_response())
}

/// POST /api/v1/routing-policy/resolve — dry-run one task:
/// {text?, task_kind?, dimensions?, input_tokens?,
///  output_tokens?, available_acp?} -> RouteDecision.
pub async fn resolve_routing(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(body): Json<Value>,
) -> ApiResult {
    let owner_id = owner_of(&identity)?;
    let policy = load_routing_policy(&st, Some(&owner_id)).await;
    let dims: TaskDimensions = if let Some(d) = body.get("dimensions") {
        serde_json::from_value(d.clone())
            .map_err(|e| err(StatusCode::BAD_REQUEST, format!("invalid dimensions: {e}")))?
    } else {
        classify_dimensions(
            body["text"].as_str().unwrap_or_default(),
            body["task_kind"].as_str(),
            body["input_tokens"].as_u64(),
            body["output_tokens"].as_u64(),
        )
    };
    let available: Vec<String> = match body.get("available_acp") {
        Some(v) => serde_json::from_value(v.clone()).unwrap_or_default(),
        None => crate::acp_proxy::available_acp_providers(&st).await,
    };
    let metrics = all_metrics(&st.pool).await;
    Ok(Json(json!(resolve_route(
        &dims,
        &policy,
        &available,
        &metrics,
        now_unix()
    )))
    .into_response())
}

/// POST /api/v1/routing-policy/actions — assignment-table edits:
/// pin {dimensions|bucket_key, target, provider_id} (user rule,
/// exact bucket), unpin {rule_id|bucket_key},
/// disable_rule/enable_rule {rule_id},
/// disable_provider/enable_provider {provider_id},
/// reset_learned {bucket_key, provider_id?}.
pub async fn routing_policy_action(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(body): Json<Value>,
) -> ApiResult {
    let owner_id = owner_of(&identity)?;
    let mut policy = load_routing_policy(&st, Some(&owner_id)).await;
    let action = body["action"].as_str().unwrap_or_default();
    match action {
        "pin" => {
            let dims: TaskDimensions = if let Some(d) = body.get("dimensions") {
                serde_json::from_value(d.clone())
                    .map_err(|e| err(StatusCode::BAD_REQUEST, format!("invalid dimensions: {e}")))?
            } else if let Some(key) = body["bucket_key"].as_str() {
                parse_bucket_key(key)
                    .ok_or_else(|| err(StatusCode::BAD_REQUEST, "unparseable bucket_key"))?
            } else {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    "pin requires dimensions or bucket_key",
                ));
            }
            .normalized();
            let target = body["target"].as_str().unwrap_or("local");
            if !matches!(target, "acp" | "local") {
                return Err(err(StatusCode::BAD_REQUEST, "target must be acp|local"));
            }
            if dims.is_local_only() && target == "acp" {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    "local-only modality cannot be pinned to ACP",
                ));
            }
            let provider = body["provider_id"].as_str().unwrap_or("local").to_string();
            let id = format!("pin:{}", dims.bucket_key());
            policy.rules.retain(|r| r.id != id);
            policy.rules.push(RoutingRule {
                id,
                source: "user".into(),
                enabled: true,
                priority: 100,
                pinned: true,
                modality: Some(dims.modality.clone()),
                operation: Some(dims.operation.clone()),
                input_bucket: Some(dims.input_bucket.clone()),
                language: Some(dims.language.clone()),
                domain: Some(dims.domain.clone()),
                quality_tier: Some(dims.quality_tier.clone()),
                latency_tier: Some(dims.latency_tier.clone()),
                target: target.into(),
                preferred_providers: vec![provider],
                note: Some("owner-pinned assignment".into()),
            });
        }
        "unpin" => {
            let id = body["rule_id"]
                .as_str()
                .map(str::to_string)
                .or_else(|| body["bucket_key"].as_str().map(|k| format!("pin:{k}")));
            let Some(id) = id else {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    "unpin requires rule_id or bucket_key",
                ));
            };
            policy.rules.retain(|r| !(r.id == id && r.pinned));
        }
        "disable_rule" | "enable_rule" => {
            let id = body["rule_id"].as_str().unwrap_or_default();
            let mut found = false;
            for r in &mut policy.rules {
                if r.id == id {
                    r.enabled = action == "enable_rule";
                    found = true;
                }
            }
            if !found {
                return Err(err(StatusCode::NOT_FOUND, format!("rule {id} not found")));
            }
        }
        "disable_provider" | "enable_provider" => {
            let id = body["provider_id"].as_str().unwrap_or_default();
            let mut found = false;
            for c in &mut policy.capabilities {
                if c.provider_id == id {
                    c.enabled = action == "enable_provider";
                    found = true;
                }
            }
            if !found {
                return Err(err(
                    StatusCode::NOT_FOUND,
                    format!("provider {id} not in capability registry"),
                ));
            }
        }
        "reset_learned" => {
            let Some(key) = body["bucket_key"].as_str() else {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    "reset_learned requires bucket_key",
                ));
            };
            policy
                .learned_resets
                .push(raxor_workflow::rsi::LearnedReset {
                    bucket_key: key.into(),
                    provider_id: body["provider_id"].as_str().map(str::to_string),
                    reset_at_unix: now_unix(),
                });
        }
        other => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!("unknown action {other:?}"),
            ))
        }
    }
    save_routing_policy(&st, &owner_id, &policy)
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(assignment_payload(&st, &owner_id).await).into_response())
}

/// Routing decision for live paths (chat Auto / workflow auto /
/// delegate tool): policy + capabilities + decayed evidence.
pub async fn routing_decision(
    st: &AppState,
    text: &str,
    task_kind: Option<&str>,
    available_acp: &[String],
) -> RouteDecision {
    let policy = load_routing_policy(st, None).await;
    let dims = classify_dimensions(text, task_kind, None, None);
    let metrics = all_metrics(&st.pool).await;
    resolve_route(&dims, &policy, available_acp, &metrics, now_unix())
}

pub async fn routing_decision_dims(
    st: &AppState,
    dims: &TaskDimensions,
    available_acp: &[String],
) -> RouteDecision {
    let policy = load_routing_policy(st, None).await;
    let metrics = all_metrics(&st.pool).await;
    resolve_route(dims, &policy, available_acp, &metrics, now_unix())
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
