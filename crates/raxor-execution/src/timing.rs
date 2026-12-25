//! Honest task timing (WORKFLOW-ADR §11.1, Wave R4, §15.16–17).
//!
//! Durations come from monotonic clocks in the process executing
//! the work, guarded by `process_epoch`: subtracting monotonic
//! values from different epochs is an error, never a number. A
//! restarted process finalizes the old segment's elapsed-to-date
//! and starts a new segment; recovery downtime is recorded
//! separately. Unknown durations stay `None` — zero never means
//! "not measured" (the RIGA `elapsed_ms: 0` defect, §10.1).
//! Rollups preserve overlap: wall time, active-execution union,
//! total work (sum, labelled work), queue/human wait, and critical
//! path are distinct quantities.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TimingError {
    #[error("cross-epoch monotonic subtraction rejected ({0} vs {1})")]
    CrossEpoch(String, String),
    #[error("monotonic end precedes start")]
    Negative,
    #[error("dependency cycle involving {0}")]
    Cycle(String),
}

/// A monotonic reading tagged with the process epoch that produced
/// it. Only same-epoch stamps may be subtracted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonotonicStamp {
    pub process_epoch: String,
    pub nanos: u64,
}

impl MonotonicStamp {
    pub fn new(process_epoch: impl Into<String>, nanos: u64) -> Self {
        Self {
            process_epoch: process_epoch.into(),
            nanos,
        }
    }
    /// Elapsed milliseconds from `self` to `end`.
    pub fn elapsed_ms_to(&self, end: &MonotonicStamp) -> Result<u64, TimingError> {
        if self.process_epoch != end.process_epoch {
            return Err(TimingError::CrossEpoch(
                self.process_epoch.clone(),
                end.process_epoch.clone(),
            ));
        }
        end.nanos
            .checked_sub(self.nanos)
            .map(|ns| ns / 1_000_000)
            .ok_or(TimingError::Negative)
    }
}

pub trait Clock: Send + Sync {
    fn process_epoch(&self) -> &str;
    fn now(&self) -> MonotonicStamp;
}

/// Deterministic test clock: time only moves when advanced.
pub struct TestClock {
    epoch: String,
    nanos: Mutex<u64>,
}

impl TestClock {
    pub fn new(epoch: impl Into<String>) -> Self {
        Self {
            epoch: epoch.into(),
            nanos: Mutex::new(0),
        }
    }
    pub fn advance_ms(&self, ms: u64) {
        *self.nanos.lock().unwrap() += ms * 1_000_000;
    }
}

impl Clock for TestClock {
    fn process_epoch(&self) -> &str {
        &self.epoch
    }
    fn now(&self) -> MonotonicStamp {
        MonotonicStamp::new(self.epoch.clone(), *self.nanos.lock().unwrap())
    }
}

/// One process-epoch segment of a task's measurement. On restart,
/// the old segment is finalized with its elapsed-to-date and a new
/// segment starts; downtime between segments is its own quantity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimingSegment {
    pub process_epoch: String,
    pub started: MonotonicStamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<MonotonicStamp>,
    /// Finalized elapsed for this segment (persisted before
    /// restart so it survives the epoch change).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finalized_elapsed_ms: Option<u64>,
}

impl TimingSegment {
    pub fn start(clock: &dyn Clock) -> Self {
        Self {
            process_epoch: clock.process_epoch().to_string(),
            started: clock.now(),
            ended: None,
            finalized_elapsed_ms: None,
        }
    }
    pub fn finalize(&mut self, clock: &dyn Clock) -> Result<u64, TimingError> {
        let end = clock.now();
        let elapsed = self.started.elapsed_ms_to(&end)?;
        self.ended = Some(end);
        self.finalized_elapsed_ms = Some(elapsed);
        Ok(elapsed)
    }
}

/// Total measured elapsed across segments: sum of finalized
/// segment durations. Open segments contribute `None` overall
/// (unknown), and recovery downtime is never folded in silently.
pub fn segments_total_ms(segments: &[TimingSegment]) -> Option<u64> {
    let mut total = 0u64;
    for segment in segments {
        total += segment.finalized_elapsed_ms?;
    }
    Some(total)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntervalKind {
    Queue,
    Execution,
    ApprovalWait,
    RetryDelay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimingProvenance {
    ServerMeasured,
    ProviderReported,
    Inferred,
}

/// One measured interval on a monotonic millisecond axis (relative
/// to a run/task origin in one process epoch). `start_ms`/`end_ms`
/// are `None` when not measured — the interval then contributes to
/// `unknown_intervals`, not to any duration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimingInterval {
    pub id: String,
    pub kind: IntervalKind,
    pub start_ms: Option<u64>,
    pub end_ms: Option<u64>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    pub provenance: TimingProvenance,
}

impl TimingInterval {
    pub fn new(id: impl Into<String>, kind: IntervalKind, start_ms: u64, end_ms: u64) -> Self {
        Self {
            id: id.into(),
            kind,
            start_ms: Some(start_ms),
            end_ms: Some(end_ms),
            depends_on: Vec::new(),
            provenance: TimingProvenance::ServerMeasured,
        }
    }
    pub fn unknown(id: impl Into<String>, kind: IntervalKind) -> Self {
        Self {
            id: id.into(),
            kind,
            start_ms: None,
            end_ms: None,
            depends_on: Vec::new(),
            provenance: TimingProvenance::ServerMeasured,
        }
    }
    pub fn duration_ms(&self) -> Option<u64> {
        match (self.start_ms, self.end_ms) {
            (Some(start), Some(end)) => end.checked_sub(start),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimingRollup {
    /// Wall-clock span (max end − min start over known intervals,
    /// or the caller-supplied run wall time).
    pub wall_ms: Option<u64>,
    /// Union of execution intervals: overlapping branches count
    /// once. This is active time, not work.
    pub active_execution_ms: Option<u64>,
    /// Sum of execution durations, labelled work — may exceed wall.
    pub total_work_ms: Option<u64>,
    pub queue_wait_ms: Option<u64>,
    pub approval_wait_ms: Option<u64>,
    pub retry_delay_ms: Option<u64>,
    /// Longest dependency path. `None` when any interval on the
    /// graph is unmeasured or dependencies are cyclic.
    pub critical_path_ms: Option<u64>,
    pub critical_path_ids: Vec<String>,
    /// True when dependencies were inferred rather than explicit.
    pub critical_path_estimated: bool,
    pub unknown_intervals: u64,
}

/// Union length of `[start, end)` spans; overlaps counted once.
fn union_ms(spans: &[(u64, u64)]) -> Option<u64> {
    if spans.is_empty() {
        return None;
    }
    let mut sorted = spans.to_vec();
    sorted.sort_unstable();
    let mut total = 0u64;
    let (mut cur_start, mut cur_end) = sorted[0];
    for (start, end) in sorted.into_iter().skip(1) {
        if start <= cur_end {
            cur_end = cur_end.max(end);
        } else {
            total += cur_end - cur_start;
            cur_start = start;
            cur_end = end;
        }
    }
    total += cur_end - cur_start;
    Some(total)
}

fn kind_spans(intervals: &[TimingInterval], kind: IntervalKind) -> Vec<(u64, u64)> {
    intervals
        .iter()
        .filter(|i| i.kind == kind)
        .filter_map(|i| match (i.start_ms, i.end_ms) {
            (Some(s), Some(e)) if e >= s => Some((s, e)),
            _ => None,
        })
        .collect()
}

/// Roll intervals up without summing overlaps as wall time.
/// `dependencies_explicit=false` labels the critical path
/// estimated (§11.1).
pub fn rollup(
    intervals: &[TimingInterval],
    wall_ms: Option<u64>,
    dependencies_explicit: bool,
) -> TimingRollup {
    let unknown = intervals
        .iter()
        .filter(|i| i.duration_ms().is_none())
        .count() as u64;
    let wall = wall_ms.or_else(|| {
        let starts: Vec<u64> = intervals.iter().filter_map(|i| i.start_ms).collect();
        let ends: Vec<u64> = intervals.iter().filter_map(|i| i.end_ms).collect();
        match (starts.iter().min(), ends.iter().max()) {
            (Some(s), Some(e)) if e >= s => Some(e - s),
            _ => None,
        }
    });
    let execution = kind_spans(intervals, IntervalKind::Execution);
    let total_work = if execution.is_empty() {
        None
    } else {
        Some(execution.iter().map(|(s, e)| e - s).sum())
    };
    let (critical_path_ms, critical_path_ids) = critical_path(intervals);
    TimingRollup {
        wall_ms: wall,
        active_execution_ms: union_ms(&execution),
        total_work_ms: total_work,
        queue_wait_ms: union_ms(&kind_spans(intervals, IntervalKind::Queue)),
        approval_wait_ms: union_ms(&kind_spans(intervals, IntervalKind::ApprovalWait)),
        retry_delay_ms: union_ms(&kind_spans(intervals, IntervalKind::RetryDelay)),
        critical_path_ms,
        critical_path_ids,
        critical_path_estimated: !dependencies_explicit,
        unknown_intervals: unknown,
    }
}

/// Longest dependency path (sum of interval durations along the
/// path). Returns `(None, [])` if any interval is unmeasured or
/// the graph is cyclic — an honest unknown, not a guess.
pub fn critical_path(intervals: &[TimingInterval]) -> (Option<u64>, Vec<String>) {
    if intervals.iter().any(|i| i.duration_ms().is_none()) {
        return (None, Vec::new());
    }
    let by_id: HashMap<&str, &TimingInterval> =
        intervals.iter().map(|i| (i.id.as_str(), i)).collect();
    // DFS memo: id -> (path_ms, path_ids) ending at id.
    fn solve<'a>(
        id: &'a str,
        by_id: &HashMap<&'a str, &'a TimingInterval>,
        memo: &mut HashMap<&'a str, Option<(u64, Vec<String>)>>,
        visiting: &mut Vec<&'a str>,
    ) -> Option<(u64, Vec<String>)> {
        if let Some(hit) = memo.get(id) {
            return hit.clone();
        }
        if visiting.contains(&id) {
            return None; // cycle
        }
        let interval = by_id.get(id)?;
        visiting.push(id);
        let mut best: Option<(u64, Vec<String>)> = Some((0, Vec::new()));
        for dep in &interval.depends_on {
            match solve(dep, by_id, memo, visiting) {
                Some(candidate) => {
                    if best.as_ref().is_none_or(|b| candidate.0 > b.0) {
                        best = Some(candidate);
                    }
                }
                None => {
                    visiting.pop();
                    memo.insert(id, None);
                    return None;
                }
            }
        }
        visiting.pop();
        let (base, mut path) = best.unwrap_or((0, Vec::new()));
        path.push(id.to_string());
        let result = Some((base + interval.duration_ms().unwrap_or(0), path));
        memo.insert(id, result.clone());
        result
    }
    let mut memo = HashMap::new();
    let mut best: Option<(u64, Vec<String>)> = None;
    for interval in intervals {
        match solve(&interval.id, &by_id, &mut memo, &mut Vec::new()) {
            Some(candidate) => {
                if best.as_ref().is_none_or(|b| candidate.0 > b.0) {
                    best = Some(candidate);
                }
            }
            None => return (None, Vec::new()),
        }
    }
    match best {
        Some((ms, ids)) => (Some(ms), ids),
        None => (None, Vec::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cross_epoch_subtraction_is_rejected() {
        let a = MonotonicStamp::new("epoch-1", 1_000_000);
        let b = MonotonicStamp::new("epoch-2", 5_000_000);
        assert!(matches!(
            a.elapsed_ms_to(&b),
            Err(TimingError::CrossEpoch(..))
        ));
        let c = MonotonicStamp::new("epoch-1", 4_500_000);
        assert_eq!(a.elapsed_ms_to(&c).unwrap(), 3);
        assert_eq!(c.elapsed_ms_to(&a), Err(TimingError::Negative));
    }

    #[test]
    fn deterministic_clock_and_segments() {
        let clock = TestClock::new("epoch-1");
        let mut segment = TimingSegment::start(&clock);
        clock.advance_ms(120);
        assert_eq!(segment.finalize(&clock).unwrap(), 120);
        // Restart: new epoch, new segment; downtime is separate.
        let clock2 = TestClock::new("epoch-2");
        let mut segment2 = TimingSegment::start(&clock2);
        clock2.advance_ms(30);
        assert_eq!(segment2.finalize(&clock2).unwrap(), 30);
        assert_eq!(segments_total_ms(&[segment, segment2]), Some(150));
        let open = TimingSegment::start(&clock2);
        assert_eq!(segments_total_ms(&[open]), None);
    }

    #[test]
    fn overlapping_branches_are_not_summed_as_wall() {
        // Two parallel 100ms branches inside a 120ms wall span,
        // plus queue/approval/retry waits.
        let intervals = vec![
            TimingInterval::new("queue", IntervalKind::Queue, 0, 10),
            TimingInterval::new("a", IntervalKind::Execution, 10, 110),
            TimingInterval::new("b", IntervalKind::Execution, 20, 120),
            TimingInterval::new("gate", IntervalKind::ApprovalWait, 30, 50),
            TimingInterval::new("retry", IntervalKind::RetryDelay, 110, 115),
        ];
        let r = rollup(&intervals, None, true);
        assert_eq!(r.wall_ms, Some(120));
        // Union 10..120 = 110, not 100+100.
        assert_eq!(r.active_execution_ms, Some(110));
        assert_eq!(r.total_work_ms, Some(200));
        assert_eq!(r.queue_wait_ms, Some(10));
        assert_eq!(r.approval_wait_ms, Some(20));
        assert_eq!(r.retry_delay_ms, Some(5));
        assert_eq!(r.unknown_intervals, 0);
    }

    #[test]
    fn critical_path_follows_dependencies() {
        let mut a = TimingInterval::new("a", IntervalKind::Execution, 0, 50);
        a.depends_on = vec![];
        let mut b = TimingInterval::new("b", IntervalKind::Execution, 0, 80);
        b.depends_on = vec![];
        let mut c = TimingInterval::new("c", IntervalKind::Execution, 80, 110);
        c.depends_on = vec!["a".into(), "b".into()];
        let r = rollup(&[a, b, c], Some(110), true);
        assert_eq!(r.critical_path_ms, Some(110)); // b(80)+c(30)
        assert_eq!(r.critical_path_ids, vec!["b", "c"]);
        assert!(!r.critical_path_estimated);
    }

    #[test]
    fn unknown_intervals_stay_unknown() {
        let intervals = vec![
            TimingInterval::new("a", IntervalKind::Execution, 0, 50),
            TimingInterval::unknown("b", IntervalKind::Execution),
        ];
        let r = rollup(&intervals, None, false);
        assert_eq!(r.unknown_intervals, 1);
        assert_eq!(r.critical_path_ms, None);
        assert!(r.critical_path_estimated);
        // Known active time still reported; unknown is not zeroed in.
        assert_eq!(r.active_execution_ms, Some(50));
        let empty = rollup(&[], None, true);
        assert_eq!(empty.wall_ms, None);
        assert_eq!(empty.active_execution_ms, None);
        assert_eq!(empty.total_work_ms, None);
    }

    #[test]
    fn dependency_cycle_is_unknown_not_a_number() {
        let mut a = TimingInterval::new("a", IntervalKind::Execution, 0, 10);
        a.depends_on = vec!["b".into()];
        let mut b = TimingInterval::new("b", IntervalKind::Execution, 0, 10);
        b.depends_on = vec!["a".into()];
        assert_eq!(critical_path(&[a, b]).0, None);
    }
}
