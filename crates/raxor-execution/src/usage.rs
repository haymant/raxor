//! Usage accounting (WORKFLOW-ADR §10 R3, §15.18).
//!
//! Adapted from RIGA `crates/riga-server/src/usage.rs` at baseline
//! `7f0bc6e` (MIT, Copyright (c) 2026 Haymant): per-request records,
//! `provider_reported` / `tokenizer_counted` / `estimated` accounting
//! source, per-field completeness flags, null-not-zero unavailable
//! counts, stable cursor pagination (page size clamped to 25), and
//! idempotent append by record id. Changes for RAXOR: records key to
//! RAXOR task / provider-run / workflow-run / workflow-template /
//! conversation ids (never a RIGA session id), and every record
//! declares its semantics. Only `delta` records (one provider/model
//! request) are summed. `snapshot` records (e.g. an ACP
//! `usage_update` reporting context occupancy `used`/`size` and a
//! cumulative cost) are never summed as deltas: aggregation exposes
//! the latest snapshot separately (§10 R3 exit criteria).

use crate::{AccountingSource, UsageCompleteness, UsageRecord, UsageSemantics};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const DEFAULT_USAGE_PAGE_SIZE: usize = 25;
pub const MAX_USAGE_PAGE_SIZE: usize = 25;

/// Completeness derived from what a record actually carries.
/// `Complete` requires both input and output counts on a delta
/// record; a snapshot is at most `Partial` (it says nothing about
/// per-request input/output), and a record with no counts at all is
/// `Unknown` — missing usage is never dressed up as zero.
pub fn derive_completeness(record: &UsageRecord) -> UsageCompleteness {
    match record.semantics {
        UsageSemantics::Delta => match (record.input_tokens, record.output_tokens) {
            (Some(_), Some(_)) => UsageCompleteness::Complete,
            (None, None) if record.cached_tokens.is_none() => UsageCompleteness::Unknown,
            _ => UsageCompleteness::Partial,
        },
        UsageSemantics::Snapshot => {
            if record.context_used_tokens.is_none()
                && record.context_size_tokens.is_none()
                && record.cost_amount.is_none()
                && record.input_tokens.is_none()
                && record.output_tokens.is_none()
            {
                UsageCompleteness::Unknown
            } else {
                UsageCompleteness::Partial
            }
        }
    }
}

/// Normalize a record before persistence: completeness is derived,
/// never trusted from the caller, so a partial record cannot be
/// stored as complete.
pub fn normalize(mut record: UsageRecord) -> UsageRecord {
    record.completeness = derive_completeness(&record);
    record
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageCursor {
    pub timestamp_ms: u64,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsagePage {
    pub records: Vec<UsageRecord>,
    pub next_cursor: Option<UsageCursor>,
    pub has_more: bool,
    pub limit: usize,
}

/// Stable cursor page, newest first (RIGA semantics): ordering is
/// `(timestamp_ms, usage_id)` descending, so equal timestamps page
/// without duplicates or gaps. Limit clamps to `1..=25`.
pub fn page(
    records: &[UsageRecord],
    limit: Option<usize>,
    cursor: Option<&UsageCursor>,
) -> UsagePage {
    let limit = limit
        .unwrap_or(DEFAULT_USAGE_PAGE_SIZE)
        .clamp(1, MAX_USAGE_PAGE_SIZE);
    let mut matching: Vec<UsageRecord> = records
        .iter()
        .filter(|record| {
            cursor.is_none_or(|cursor| {
                (record.timestamp_ms, record.usage_id.as_str())
                    < (cursor.timestamp_ms, cursor.id.as_str())
            })
        })
        .cloned()
        .collect();
    matching.sort_by(|left, right| {
        right
            .timestamp_ms
            .cmp(&left.timestamp_ms)
            .then_with(|| right.usage_id.cmp(&left.usage_id))
    });
    let has_more = matching.len() > limit;
    matching.truncate(limit);
    let next_cursor = has_more
        .then(|| {
            matching.last().map(|record| UsageCursor {
                timestamp_ms: record.timestamp_ms,
                id: record.usage_id.clone(),
            })
        })
        .flatten();
    UsagePage {
        records: matching,
        next_cursor,
        has_more,
        limit,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LatestSnapshot {
    pub usage_id: String,
    pub timestamp_ms: u64,
    pub context_used_tokens: Option<u64>,
    pub context_size_tokens: Option<u64>,
    pub cost_amount: Option<f64>,
    pub cost_currency: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderModelUsage {
    pub provider_id: Option<String>,
    pub model: Option<String>,
    pub request_count: u64,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
}

/// Aggregate over a set of records. Token totals sum **delta**
/// records only; snapshot records contribute `snapshot_count` and
/// `latest_snapshot`, never token sums. A total is `None` when no
/// delta record reported that field (unknown, not zero), and the
/// per-field `*_complete` flags say whether every delta record
/// reported it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageStats {
    pub request_count: u64,
    pub delta_request_count: u64,
    pub snapshot_count: u64,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    pub input_complete: bool,
    pub output_complete: bool,
    pub cached_complete: bool,
    pub completeness: UsageCompleteness,
    pub provider_reported_requests: u64,
    pub tokenizer_counted_requests: u64,
    pub estimated_requests: u64,
    /// Sum of delta-record costs per currency. Snapshot (cumulative)
    /// costs are excluded; see `latest_snapshot.cost_amount`.
    pub cost_delta_totals: Vec<CostTotal>,
    pub latest_snapshot: Option<LatestSnapshot>,
    pub by_provider_model: Vec<ProviderModelUsage>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CostTotal {
    pub amount: f64,
    pub currency: Option<String>,
}

pub fn stats(records: &[UsageRecord]) -> UsageStats {
    let deltas: Vec<&UsageRecord> = records
        .iter()
        .filter(|r| r.semantics == UsageSemantics::Delta)
        .collect();
    let snapshots: Vec<&UsageRecord> = records
        .iter()
        .filter(|r| r.semantics == UsageSemantics::Snapshot)
        .collect();
    let aggregate = |select: fn(&UsageRecord) -> Option<u64>| {
        let available: Vec<u64> = deltas.iter().filter_map(|r| select(r)).collect();
        (!available.is_empty()).then(|| available.into_iter().sum())
    };
    let complete = |select: fn(&UsageRecord) -> Option<u64>| {
        !deltas.is_empty() && deltas.iter().all(|r| select(r).is_some())
    };
    let mut out = UsageStats {
        request_count: records.len() as u64,
        delta_request_count: deltas.len() as u64,
        snapshot_count: snapshots.len() as u64,
        input_tokens: aggregate(|r| r.input_tokens),
        output_tokens: aggregate(|r| r.output_tokens),
        cached_tokens: aggregate(|r| r.cached_tokens),
        input_complete: complete(|r| r.input_tokens),
        output_complete: complete(|r| r.output_tokens),
        cached_complete: complete(|r| r.cached_tokens),
        completeness: UsageCompleteness::Unknown,
        provider_reported_requests: 0,
        tokenizer_counted_requests: 0,
        estimated_requests: 0,
        cost_delta_totals: Vec::new(),
        latest_snapshot: None,
        by_provider_model: Vec::new(),
    };
    for record in records {
        match record.accounting_source {
            AccountingSource::ProviderReported => out.provider_reported_requests += 1,
            AccountingSource::TokenizerCounted => out.tokenizer_counted_requests += 1,
            AccountingSource::Estimated => out.estimated_requests += 1,
        }
    }
    for record in &deltas {
        if let Some(amount) = record.cost_amount {
            match out
                .cost_delta_totals
                .iter_mut()
                .find(|c| c.currency == record.cost_currency)
            {
                Some(total) => total.amount += amount,
                None => out.cost_delta_totals.push(CostTotal {
                    amount,
                    currency: record.cost_currency.clone(),
                }),
            }
        }
    }
    out.latest_snapshot = snapshots
        .iter()
        .max_by(|a, b| {
            (a.timestamp_ms, a.request_order, a.usage_id.as_str()).cmp(&(
                b.timestamp_ms,
                b.request_order,
                b.usage_id.as_str(),
            ))
        })
        .map(|r| LatestSnapshot {
            usage_id: r.usage_id.clone(),
            timestamp_ms: r.timestamp_ms,
            context_used_tokens: r.context_used_tokens,
            context_size_tokens: r.context_size_tokens,
            cost_amount: r.cost_amount,
            cost_currency: r.cost_currency.clone(),
        });
    // Provider/model breakdown over delta records only.
    let mut groups: BTreeMap<(Option<String>, Option<String>), Vec<&UsageRecord>> = BTreeMap::new();
    for record in &deltas {
        groups
            .entry((record.provider_id.clone(), record.model.clone()))
            .or_default()
            .push(record);
    }
    out.by_provider_model = groups
        .into_iter()
        .map(|((provider_id, model), group)| {
            let sum = |select: fn(&UsageRecord) -> Option<u64>| {
                let available: Vec<u64> = group.iter().filter_map(|r| select(r)).collect();
                (!available.is_empty()).then(|| available.into_iter().sum())
            };
            ProviderModelUsage {
                provider_id,
                model,
                request_count: group.len() as u64,
                input_tokens: sum(|r| r.input_tokens),
                output_tokens: sum(|r| r.output_tokens),
                cached_tokens: sum(|r| r.cached_tokens),
            }
        })
        .collect();
    out.completeness = if out.input_complete && out.output_complete {
        UsageCompleteness::Complete
    } else if out.input_tokens.is_some()
        || out.output_tokens.is_some()
        || out.cached_tokens.is_some()
        || out.latest_snapshot.is_some()
    {
        UsageCompleteness::Partial
    } else {
        UsageCompleteness::Unknown
    };
    out
}

/// Per-dimension views over the same record set, with a
/// reconciliation check: for every dimension, group totals plus the
/// unassigned remainder must equal the overall totals (request
/// counts and each token field). This is the R3 exit criterion
/// "per-task, per-run, per-workflow and per-conversation views
/// reconcile" as a checkable value, not a hope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageReconciliation {
    pub total: UsageStats,
    pub by_task: BTreeMap<String, UsageStats>,
    pub by_run: BTreeMap<String, UsageStats>,
    pub by_workflow_run: BTreeMap<String, UsageStats>,
    pub by_workflow_template: BTreeMap<String, UsageStats>,
    pub by_conversation: BTreeMap<String, UsageStats>,
    /// Records with no key on that dimension, per dimension name.
    pub unassigned: BTreeMap<String, UsageStats>,
    pub reconciles: bool,
    pub discrepancies: Vec<String>,
}

fn group_by<'a>(
    records: &'a [UsageRecord],
    key: fn(&UsageRecord) -> Option<&str>,
) -> (BTreeMap<String, UsageStats>, UsageStats) {
    let mut groups: BTreeMap<String, Vec<UsageRecord>> = BTreeMap::new();
    let mut unassigned: Vec<UsageRecord> = Vec::new();
    for record in records {
        match key(record) {
            Some(k) => groups
                .entry(k.to_string())
                .or_default()
                .push(record.clone()),
            None => unassigned.push(record.clone()),
        }
    }
    (
        groups.into_iter().map(|(k, v)| (k, stats(&v))).collect(),
        stats(&unassigned),
    )
}

pub fn reconcile(records: &[UsageRecord]) -> UsageReconciliation {
    let total = stats(records);
    let (by_task, un_task) = group_by(records, |r| r.task_id.as_deref());
    let (by_run, un_run) = group_by(records, |r| r.run_id.as_deref());
    let (by_workflow_run, un_wfr) = group_by(records, |r| r.workflow_run_id.as_deref());
    let (by_workflow_template, un_wft) = group_by(records, |r| r.workflow_template_id.as_deref());
    let (by_conversation, un_conv) = group_by(records, |r| r.conversation_id.as_deref());
    let mut unassigned = BTreeMap::new();
    unassigned.insert("task".to_string(), un_task);
    unassigned.insert("run".to_string(), un_run);
    unassigned.insert("workflow_run".to_string(), un_wfr);
    unassigned.insert("workflow_template".to_string(), un_wft);
    unassigned.insert("conversation".to_string(), un_conv);

    let mut discrepancies = Vec::new();
    let dimensions: [(&str, &BTreeMap<String, UsageStats>); 5] = [
        ("task", &by_task),
        ("run", &by_run),
        ("workflow_run", &by_workflow_run),
        ("workflow_template", &by_workflow_template),
        ("conversation", &by_conversation),
    ];
    for (name, groups) in dimensions {
        let un = &unassigned[name];
        let count: u64 = groups.values().map(|s| s.request_count).sum::<u64>() + un.request_count;
        if count != total.request_count {
            discrepancies.push(format!(
                "{name}: request_count {count} != total {}",
                total.request_count
            ));
        }
        for (field, pick) in [
            (
                "input_tokens",
                (|s: &UsageStats| s.input_tokens) as fn(&UsageStats) -> Option<u64>,
            ),
            (
                "output_tokens",
                (|s: &UsageStats| s.output_tokens) as fn(&UsageStats) -> Option<u64>,
            ),
            (
                "cached_tokens",
                (|s: &UsageStats| s.cached_tokens) as fn(&UsageStats) -> Option<u64>,
            ),
        ] {
            let summed: Option<u64> = {
                let parts: Vec<u64> = groups.values().filter_map(pick).chain(pick(un)).collect();
                (!parts.is_empty()).then(|| parts.into_iter().sum())
            };
            if summed != pick(&total) {
                discrepancies.push(format!(
                    "{name}: {field} {summed:?} != total {:?}",
                    pick(&total)
                ));
            }
        }
    }
    UsageReconciliation {
        reconciles: discrepancies.is_empty(),
        discrepancies,
        total,
        by_task,
        by_run,
        by_workflow_run,
        by_workflow_template,
        by_conversation,
        unassigned,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delta(id: &str, input: Option<u64>, output: Option<u64>) -> UsageRecord {
        UsageRecord {
            usage_id: id.into(),
            task_id: Some("task-1".into()),
            run_id: Some("run-1".into()),
            workflow_run_id: Some("wfr-1".into()),
            workflow_template_id: Some("tpl-1".into()),
            conversation_id: Some("conv-1".into()),
            request_order: 1,
            timestamp_ms: 100,
            provider_id: Some("provider-a".into()),
            model: Some("model-a".into()),
            api: Some("responses".into()),
            input_tokens: input,
            output_tokens: output,
            cached_tokens: None,
            context_used_tokens: None,
            context_size_tokens: None,
            cost_amount: None,
            cost_currency: None,
            input_budget: None,
            output_budget: None,
            semantics: UsageSemantics::Delta,
            accounting_source: AccountingSource::ProviderReported,
            completeness: UsageCompleteness::Unknown,
        }
    }

    fn snapshot(id: &str, used: u64, ts: u64) -> UsageRecord {
        UsageRecord {
            semantics: UsageSemantics::Snapshot,
            context_used_tokens: Some(used),
            context_size_tokens: Some(1000),
            cost_amount: Some(used as f64 / 100.0),
            cost_currency: Some("USD".into()),
            timestamp_ms: ts,
            input_tokens: None,
            output_tokens: None,
            ..delta(id, None, None)
        }
    }

    #[test]
    fn snapshots_are_never_summed_as_deltas() {
        let records = vec![
            snapshot("s1", 100, 1),
            snapshot("s2", 250, 2),
            delta("d1", Some(10), Some(4)),
        ];
        let s = stats(&records);
        assert_eq!(s.input_tokens, Some(10));
        assert_eq!(s.output_tokens, Some(4));
        assert_eq!(s.snapshot_count, 2);
        assert_eq!(s.delta_request_count, 1);
        let latest = s.latest_snapshot.unwrap();
        assert_eq!(latest.context_used_tokens, Some(250));
        assert_eq!(latest.cost_amount, Some(2.5));
        // Cumulative snapshot cost is not summed into delta cost.
        assert!(s.cost_delta_totals.is_empty());
    }

    #[test]
    fn missing_counts_stay_unknown_not_zero() {
        let s = stats(&[delta("d1", None, None)]);
        assert_eq!(s.input_tokens, None);
        assert_eq!(s.output_tokens, None);
        assert!(!s.input_complete);
        assert_eq!(s.completeness, UsageCompleteness::Unknown);
        let empty = stats(&[]);
        assert_eq!(empty.request_count, 0);
        assert_eq!(empty.input_tokens, None);
        assert_eq!(empty.completeness, UsageCompleteness::Unknown);
    }

    #[test]
    fn partial_and_source_counts_preserved() {
        let mut a = delta("a", Some(10), None);
        a.accounting_source = AccountingSource::Estimated;
        let mut b = delta("b", Some(20), Some(3));
        b.cached_tokens = Some(5);
        b.accounting_source = AccountingSource::TokenizerCounted;
        let s = stats(&[a, b]);
        assert_eq!(s.input_tokens, Some(30));
        assert!(s.input_complete);
        assert_eq!(s.output_tokens, Some(3));
        assert!(!s.output_complete);
        assert_eq!(s.cached_tokens, Some(5));
        assert!(!s.cached_complete);
        assert_eq!(s.estimated_requests, 1);
        assert_eq!(s.tokenizer_counted_requests, 1);
        assert_eq!(s.completeness, UsageCompleteness::Partial);
    }

    #[test]
    fn normalize_derives_completeness() {
        let mut r = delta("x", Some(1), None);
        r.completeness = UsageCompleteness::Complete; // caller lie
        assert_eq!(normalize(r).completeness, UsageCompleteness::Partial);
        assert_eq!(
            normalize(delta("y", Some(1), Some(2))).completeness,
            UsageCompleteness::Complete
        );
        assert_eq!(
            normalize(snapshot("z", 10, 1)).completeness,
            UsageCompleteness::Partial
        );
    }

    #[test]
    fn views_reconcile_across_dimensions() {
        let mut orphan = delta("orphan", Some(7), Some(1));
        orphan.task_id = None;
        orphan.workflow_run_id = None;
        orphan.workflow_template_id = None;
        let mut other = delta("other", Some(3), Some(2));
        other.task_id = Some("task-2".into());
        other.run_id = Some("run-2".into());
        let records = vec![
            delta("a", Some(10), Some(4)),
            other,
            orphan,
            snapshot("s1", 100, 5),
        ];
        let r = reconcile(&records);
        assert!(r.reconciles, "{:?}", r.discrepancies);
        assert_eq!(r.total.input_tokens, Some(20));
        assert_eq!(r.by_task["task-1"].input_tokens, Some(10));
        assert_eq!(r.unassigned["task"].input_tokens, Some(7));
        assert_eq!(r.by_conversation["conv-1"].request_count, 4);
        assert_eq!(r.by_workflow_template["tpl-1"].input_tokens, Some(13));
    }

    #[test]
    fn cursor_pages_are_stable_at_equal_timestamps() {
        // RIGA fixture semantics: equal timestamps, fixed page bounds.
        let mut records: Vec<UsageRecord> = ["a", "b", "c"]
            .iter()
            .map(|id| {
                let mut r = delta(id, Some(1), Some(1));
                r.timestamp_ms = 5;
                r
            })
            .collect();
        records.push(delta("newer", Some(1), Some(1))); // ts 100
        let first = page(&records, Some(2), None);
        assert_eq!(
            first
                .records
                .iter()
                .map(|r| r.usage_id.as_str())
                .collect::<Vec<_>>(),
            vec!["newer", "c"]
        );
        assert!(first.has_more);
        let second = page(&records, Some(2), first.next_cursor.as_ref());
        assert_eq!(
            second
                .records
                .iter()
                .map(|r| r.usage_id.as_str())
                .collect::<Vec<_>>(),
            vec!["b", "a"]
        );
        assert!(!second.has_more);
        assert_eq!(page(&records, Some(1000), None).limit, 25);
        assert_eq!(page(&records, None, None).limit, 25);
    }
}
