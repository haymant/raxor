//! Resource sample contract + bounded storage (WORKFLOW-ADR
//! §11.2, Wave R4, §15.18).
//!
//! Scopes are explicit and cannot be misattributed: `server_process`
//! and `host_system` describe the environment, never the agent
//! task; `child_pid_tree` is task-attributable only when the worker
//! identified the tree (incomplete trees carry `partial_coverage`).
//! Unsupported sensors are `None` with validity `unknown` — zero
//! never means "not measured". Storage is bounded: at most 300 raw
//! samples per task, then one-minute rollup buckets, compacted to
//! hourly after 24h and to a per-task final summary after 30 days.
//! Raw samples may be pruned only after their rollup is committed.

use crate::{ResourceSample, ResourceScope, SampleValidity};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const DEFAULT_SAMPLE_INTERVAL_MS: u64 = 2_000;
pub const MIN_SAMPLE_INTERVAL_MS: u64 = 1_000;
pub const MAX_SAMPLE_INTERVAL_MS: u64 = 5_000;
pub const MAX_RAW_SAMPLES_PER_TASK: usize = 300;
pub const MINUTE_BUCKET_MS: u64 = 60_000;
pub const HOUR_BUCKET_MS: u64 = 3_600_000;
pub const MINUTE_RETENTION_MS: u64 = 24 * HOUR_BUCKET_MS;
pub const HOURLY_RETENTION_MS: u64 = 30 * 24 * HOUR_BUCKET_MS;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SamplingConfig {
    pub interval_ms: u64,
    pub raw_cap_per_task: usize,
}

impl Default for SamplingConfig {
    fn default() -> Self {
        Self {
            interval_ms: DEFAULT_SAMPLE_INTERVAL_MS,
            raw_cap_per_task: MAX_RAW_SAMPLES_PER_TASK,
        }
    }
}

impl SamplingConfig {
    /// §11.2: deployments may configure 1–5 seconds; anything
    /// outside is clamped, and the raw cap never exceeds 300.
    pub fn clamped(interval_ms: u64, raw_cap_per_task: usize) -> Self {
        Self {
            interval_ms: interval_ms.clamp(MIN_SAMPLE_INTERVAL_MS, MAX_SAMPLE_INTERVAL_MS),
            raw_cap_per_task: raw_cap_per_task.min(MAX_RAW_SAMPLES_PER_TASK),
        }
    }
}

/// Stable scope key used in storage. The scope kind is part of the
/// key so a server-process sample can never be read back as a
/// child-pid-tree (task) sample.
pub fn scope_key(scope: &ResourceScope) -> String {
    match scope {
        ResourceScope::ServerProcess => "server_process".to_string(),
        ResourceScope::ChildPidTree { root_pid } => format!("child_pid_tree:{root_pid}"),
        ResourceScope::Task { task_id } => format!("task:{task_id}"),
        ResourceScope::HostSystem => "host_system".to_string(),
        ResourceScope::Gpu { device_index } => format!("gpu:{device_index}"),
    }
}

/// True only for scopes attributable to the task's own work.
pub fn is_task_attributable(scope: &ResourceScope) -> bool {
    matches!(
        scope,
        ResourceScope::ChildPidTree { .. } | ResourceScope::Task { .. }
    )
}

/// A sample is stale when it is older than two sampling intervals;
/// stale samples must not drive admission as if live (R5).
pub fn validity_at(sample: &ResourceSample, now_ms: u64, interval_ms: u64) -> SampleValidity {
    if sample.validity == SampleValidity::Unknown {
        return SampleValidity::Unknown;
    }
    match sample.sampled_at_ms {
        Some(sampled) if now_ms.saturating_sub(sampled) > interval_ms.saturating_mul(2) => {
            SampleValidity::Stale
        }
        Some(_) => sample.validity,
        None => SampleValidity::Unknown,
    }
}

/// One metric point extracted from a sample. Unknown (`None`)
/// metrics produce no point — they are never stored as zero.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MetricPoint {
    pub task_id: Option<String>,
    pub workflow_run_id: Option<String>,
    pub scope_key: String,
    pub metric: String,
    pub value: f64,
    pub unit: String,
    pub sampled_at_ms: u64,
    pub source: String,
    pub validity: SampleValidity,
    pub partial_coverage: bool,
}

pub fn metric_points(sample: &ResourceSample) -> Vec<MetricPoint> {
    let Some(sampled_at_ms) = sample.sampled_at_ms else {
        return Vec::new();
    };
    let fields: [(&str, Option<f64>, &str); 8] = [
        ("cpu_time_ms", sample.cpu_time_ms.map(|v| v as f64), "ms"),
        ("cpu_percent", sample.cpu_percent, "percent_of_one_core"),
        ("rss_bytes", sample.rss_bytes.map(|v| v as f64), "bytes"),
        (
            "peak_rss_bytes",
            sample.peak_rss_bytes.map(|v| v as f64),
            "bytes",
        ),
        (
            "system_available_memory_bytes",
            sample.system_available_memory_bytes.map(|v| v as f64),
            "bytes",
        ),
        ("gpu_util_percent", sample.gpu_util_percent, "percent"),
        (
            "vram_used_bytes",
            sample.vram_used_bytes.map(|v| v as f64),
            "bytes",
        ),
        (
            "vram_available_bytes",
            sample.vram_available_bytes.map(|v| v as f64),
            "bytes",
        ),
    ];
    fields
        .into_iter()
        .filter_map(|(metric, value, unit)| {
            value.map(|value| MetricPoint {
                task_id: sample.task_id.clone(),
                workflow_run_id: sample.workflow_run_id.clone(),
                scope_key: scope_key(&sample.scope),
                metric: metric.to_string(),
                value,
                unit: unit.to_string(),
                sampled_at_ms,
                source: sample.source.clone(),
                validity: sample.validity,
                partial_coverage: sample.partial_coverage,
            })
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BucketKind {
    Minute,
    Hour,
    Final,
}

/// One rollup bucket (§11.2): count, first/last timestamp, min,
/// max, weighted average (sum/count), sample-quality flags.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RollupBucket {
    pub kind: BucketKind,
    pub bucket_start_ms: u64,
    pub task_id: Option<String>,
    pub workflow_run_id: Option<String>,
    pub scope_key: String,
    pub metric: String,
    pub unit: String,
    pub count: u64,
    pub first_at_ms: u64,
    pub last_at_ms: u64,
    pub min: f64,
    pub max: f64,
    pub sum: f64,
    pub partial_coverage: bool,
    pub stale_count: u64,
    pub unknown_count: u64,
}

impl RollupBucket {
    pub fn weighted_average(&self) -> Option<f64> {
        (self.count > 0).then(|| self.sum / self.count as f64)
    }
    fn key(&self) -> (BucketKind, u64, Option<String>, String, String) {
        (
            self.kind,
            self.bucket_start_ms,
            self.task_id.clone(),
            self.scope_key.clone(),
            self.metric.clone(),
        )
    }
    fn absorb_point(&mut self, point: &MetricPoint) {
        self.count += 1;
        self.first_at_ms = self.first_at_ms.min(point.sampled_at_ms);
        self.last_at_ms = self.last_at_ms.max(point.sampled_at_ms);
        self.min = self.min.min(point.value);
        self.max = self.max.max(point.value);
        self.sum += point.value;
        self.partial_coverage |= point.partial_coverage;
        match point.validity {
            SampleValidity::Stale => self.stale_count += 1,
            SampleValidity::Unknown => self.unknown_count += 1,
            SampleValidity::Valid => {}
        }
    }
    fn absorb_bucket(&mut self, other: &RollupBucket) {
        self.count += other.count;
        self.first_at_ms = self.first_at_ms.min(other.first_at_ms);
        self.last_at_ms = self.last_at_ms.max(other.last_at_ms);
        self.min = self.min.min(other.min);
        self.max = self.max.max(other.max);
        self.sum += other.sum;
        self.partial_coverage |= other.partial_coverage;
        self.stale_count += other.stale_count;
        self.unknown_count += other.unknown_count;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IngestOutcome {
    StoredRaw,
    RolledUp,
}

/// Bounded in-memory sample store implementing the §11.2 caps.
/// The server persists the same shapes; this is the reference
/// semantics and the fake-monitor test surface.
#[derive(Debug, Clone)]
pub struct SampleStore {
    config: SamplingConfig,
    raw: Vec<MetricPoint>,
    raw_sample_ids: BTreeMap<String, Vec<String>>,
    buckets: BTreeMap<(BucketKind, u64, Option<String>, String, String), RollupBucket>,
}

impl SampleStore {
    pub fn new(config: SamplingConfig) -> Self {
        Self {
            config,
            raw: Vec::new(),
            raw_sample_ids: BTreeMap::new(),
            buckets: BTreeMap::new(),
        }
    }

    pub fn raw_count(&self, task_id: &str) -> usize {
        self.raw_sample_ids.get(task_id).map_or(0, |v| v.len())
    }
    pub fn buckets(&self) -> Vec<&RollupBucket> {
        self.buckets.values().collect()
    }
    pub fn raw_points(&self) -> &[MetricPoint] {
        &self.raw
    }

    /// Ingest one sample. The first `raw_cap_per_task` samples for
    /// a task are stored raw; after the cap, sampling continues
    /// into one-minute rollup buckets.
    pub fn ingest(&mut self, sample_id: &str, sample: &ResourceSample) -> IngestOutcome {
        let points = metric_points(sample);
        let task_key = sample.task_id.clone().unwrap_or_default();
        let seen = self.raw_sample_ids.entry(task_key).or_default();
        if seen.len() < self.config.raw_cap_per_task {
            seen.push(sample_id.to_string());
            self.raw.extend(points);
            IngestOutcome::StoredRaw
        } else {
            for point in &points {
                self.rollup_point(BucketKind::Minute, point);
            }
            IngestOutcome::RolledUp
        }
    }

    fn rollup_point(&mut self, kind: BucketKind, point: &MetricPoint) {
        let bucket_start_ms = match kind {
            BucketKind::Minute => point.sampled_at_ms / MINUTE_BUCKET_MS * MINUTE_BUCKET_MS,
            BucketKind::Hour => point.sampled_at_ms / HOUR_BUCKET_MS * HOUR_BUCKET_MS,
            BucketKind::Final => 0,
        };
        let key = (
            kind,
            bucket_start_ms,
            point.task_id.clone(),
            point.scope_key.clone(),
            point.metric.clone(),
        );
        let bucket = self.buckets.entry(key).or_insert_with(|| RollupBucket {
            kind,
            bucket_start_ms,
            task_id: point.task_id.clone(),
            workflow_run_id: point.workflow_run_id.clone(),
            scope_key: point.scope_key.clone(),
            metric: point.metric.clone(),
            unit: point.unit.clone(),
            count: 0,
            first_at_ms: point.sampled_at_ms,
            last_at_ms: point.sampled_at_ms,
            min: point.value,
            max: point.value,
            sum: 0.0,
            partial_coverage: false,
            stale_count: 0,
            unknown_count: 0,
        });
        bucket.absorb_point(point);
    }

    /// Compact minute buckets older than 24h into hourly, hourly
    /// older than 30 days into the per-task final summary.
    pub fn compact(&mut self, now_ms: u64) {
        let mut moved: Vec<RollupBucket> = Vec::new();
        self.buckets.retain(|_, bucket| {
            let age = now_ms.saturating_sub(bucket.bucket_start_ms);
            let target = match bucket.kind {
                BucketKind::Minute if age > MINUTE_RETENTION_MS => Some(BucketKind::Hour),
                BucketKind::Hour if age > HOURLY_RETENTION_MS => Some(BucketKind::Final),
                _ => None,
            };
            match target {
                Some(kind) => {
                    let mut next = bucket.clone();
                    next.kind = kind;
                    next.bucket_start_ms = match kind {
                        BucketKind::Hour => {
                            bucket.bucket_start_ms / HOUR_BUCKET_MS * HOUR_BUCKET_MS
                        }
                        _ => 0,
                    };
                    moved.push(next);
                    false
                }
                None => true,
            }
        });
        for bucket in moved {
            match self.buckets.get_mut(&bucket.key()) {
                Some(existing) => existing.absorb_bucket(&bucket),
                None => {
                    self.buckets.insert(bucket.key(), bucket);
                }
            }
        }
    }

    /// Prune raw points for a task only when a committed rollup
    /// bucket covers them (§11.2). Returns points pruned; refuses
    /// (0) when no covering bucket exists.
    pub fn prune_raw_after_rollup(&mut self, task_id: &str, before_ms: u64) -> usize {
        let covered = self.buckets.values().any(|b| {
            b.task_id.as_deref() == Some(task_id) && b.last_at_ms >= before_ms.saturating_sub(1)
        });
        if !covered {
            return 0;
        }
        let before = self.raw.len();
        self.raw
            .retain(|p| !(p.task_id.as_deref() == Some(task_id) && p.sampled_at_ms < before_ms));
        before - self.raw.len()
    }
}

/// Peak of a metric over raw points + buckets for one scope.
/// `None` when never measured — not zero.
pub fn peak(
    raw: &[MetricPoint],
    buckets: &[&RollupBucket],
    scope_key: &str,
    metric: &str,
) -> Option<f64> {
    let raw_peak = raw
        .iter()
        .filter(|p| p.scope_key == scope_key && p.metric == metric)
        .map(|p| p.value)
        .fold(None::<f64>, |acc, v| Some(acc.map_or(v, |a| a.max(v))));
    let bucket_peak = buckets
        .iter()
        .filter(|b| b.scope_key == scope_key && b.metric == metric)
        .map(|b| b.max)
        .fold(None::<f64>, |acc, v| Some(acc.map_or(v, |a| a.max(v))));
    match (raw_peak, bucket_peak) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(task: &str, at_ms: u64, rss: Option<u64>) -> ResourceSample {
        ResourceSample {
            scope: ResourceScope::ChildPidTree { root_pid: 42 },
            task_id: Some(task.into()),
            workflow_run_id: Some("wfr-1".into()),
            sampled_at: "2026-12-25T00:00:00Z".into(),
            sampled_at_ms: Some(at_ms),
            source: "test".into(),
            validity: if rss.is_some() {
                SampleValidity::Valid
            } else {
                SampleValidity::Unknown
            },
            cpu_time_ms: Some(at_ms / 10),
            cpu_percent: None,
            rss_bytes: rss,
            peak_rss_bytes: rss,
            system_available_memory_bytes: None,
            gpu_util_percent: None,
            vram_used_bytes: None,
            vram_available_bytes: None,
            model_load_state: None,
            partial_coverage: false,
        }
    }

    #[test]
    fn unknown_metrics_produce_no_zero_points() {
        let points = metric_points(&sample("t1", 1000, None));
        assert!(points.iter().all(|p| p.metric != "rss_bytes"));
        assert!(points
            .iter()
            .all(|p| p.value != 0.0 || p.metric == "cpu_time_ms"));
        let unknown =
            ResourceSample::unknown(ResourceScope::HostSystem, "2026-12-25T00:00:00Z", "test");
        assert!(metric_points(&unknown).is_empty());
        assert_eq!(unknown.rss_bytes, None);
    }

    #[test]
    fn scopes_cannot_be_misattributed() {
        assert_eq!(scope_key(&ResourceScope::ServerProcess), "server_process");
        assert_eq!(scope_key(&ResourceScope::HostSystem), "host_system");
        assert!(!is_task_attributable(&ResourceScope::ServerProcess));
        assert!(!is_task_attributable(&ResourceScope::HostSystem));
        assert!(is_task_attributable(&ResourceScope::ChildPidTree {
            root_pid: 1
        }));
    }

    #[test]
    fn raw_cap_then_minute_rollups_bound_storage() {
        let mut store = SampleStore::new(SamplingConfig::clamped(2000, 300));
        for i in 0..305u64 {
            let outcome = store.ingest(&format!("s{i}"), &sample("t1", i * 2000, Some(1000 + i)));
            if i < 300 {
                assert_eq!(outcome, IngestOutcome::StoredRaw);
            } else {
                assert_eq!(outcome, IngestOutcome::RolledUp);
            }
        }
        assert_eq!(store.raw_count("t1"), 300);
        let rss_buckets: Vec<_> = store
            .buckets()
            .into_iter()
            .filter(|b| b.metric == "rss_bytes")
            .collect();
        assert!(!rss_buckets.is_empty());
        let total_count: u64 = rss_buckets.iter().map(|b| b.count).sum();
        assert_eq!(total_count, 5);
        let bucket = rss_buckets[0];
        assert_eq!(bucket.kind, BucketKind::Minute);
        assert!(bucket.weighted_average().unwrap() > 1000.0);
        // Long task: storage stays bounded no matter how long.
        for i in 305..5000u64 {
            store.ingest(&format!("s{i}"), &sample("t1", i * 2000, Some(2000)));
        }
        assert_eq!(store.raw_count("t1"), 300);
    }

    #[test]
    fn compaction_minute_to_hour_to_final() {
        let mut store = SampleStore::new(SamplingConfig::clamped(1000, 1));
        store.ingest("s0", &sample("t1", 0, Some(100)));
        store.ingest("s1", &sample("t1", 60_000, Some(300)));
        assert!(store
            .buckets()
            .iter()
            .any(|b| b.kind == BucketKind::Minute && b.metric == "rss_bytes"));
        store.compact(MINUTE_RETENTION_MS + HOUR_BUCKET_MS);
        assert!(store
            .buckets()
            .iter()
            .any(|b| b.kind == BucketKind::Hour && b.metric == "rss_bytes"));
        assert!(!store.buckets().iter().any(|b| b.kind == BucketKind::Minute));
        store.compact(HOURLY_RETENTION_MS + MINUTE_RETENTION_MS + HOUR_BUCKET_MS);
        let finals: Vec<_> = store
            .buckets()
            .into_iter()
            .filter(|b| b.kind == BucketKind::Final && b.metric == "rss_bytes")
            .collect();
        assert_eq!(finals.len(), 1);
        assert_eq!(finals[0].max, 300.0);
        assert_eq!(finals[0].count, 1);
    }

    #[test]
    fn raw_prune_requires_committed_rollup() {
        let mut store = SampleStore::new(SamplingConfig::clamped(1000, 2));
        store.ingest("s0", &sample("t1", 0, Some(100)));
        store.ingest("s1", &sample("t1", 1000, Some(100)));
        // No rollup yet: prune refused.
        assert_eq!(store.prune_raw_after_rollup("t1", 2000), 0);
        store.ingest("s2", &sample("t1", 2000, Some(100)));
        assert!(store.prune_raw_after_rollup("t1", 2000) > 0);
    }

    #[test]
    fn staleness_and_config_clamps() {
        let s = sample("t1", 10_000, Some(100));
        assert_eq!(validity_at(&s, 13_000, 2000), SampleValidity::Valid);
        assert_eq!(validity_at(&s, 15_001, 2000), SampleValidity::Stale);
        let cfg = SamplingConfig::clamped(60_000, 10_000);
        assert_eq!(cfg.interval_ms, 5000);
        assert_eq!(cfg.raw_cap_per_task, 300);
        assert_eq!(SamplingConfig::default().interval_ms, 2000);
    }
}
