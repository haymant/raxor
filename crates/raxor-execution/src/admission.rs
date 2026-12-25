//! Resource-aware admission (WORKFLOW-ADR §10 R5, §11.3,
//! §15.19–20).
//!
//! The first planner is a policy-aware admission controller, not a
//! self-modifying scheduler: declared requests/limits are checked
//! against live capacity, active concurrency, and configured
//! policy, returning an explainable `admit` / `queue` / `reject` /
//! `require_user_decision` with recorded reasons and the exact
//! inputs, so a persisted decision replays deterministically.
//! Historical estimates refine a missing request only with at
//! least 20 samples; a low-confidence estimate never overrides a
//! hard user-declared limit or capability policy, and a manual
//! override (audited, permission-gated in the server) can bypass
//! capacity/unknown-telemetry outcomes but never hard limits.

use serde::{Deserialize, Serialize};

pub const ESTIMATOR_VERSION: &str = "estimator.v1";
pub const MIN_ESTIMATOR_SAMPLES: usize = 20;
/// Below this confidence an estimate may inform queue ordering
/// only; it cannot fill a missing request for admission.
pub const MIN_ESTIMATE_CONFIDENCE: f64 = 0.5;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueuePolicy {
    #[default]
    Queue,
    Reject,
    RequireUserDecision,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AdmissionRequest {
    /// Stable class for estimator lookup (handler/profile/model).
    pub task_class: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_class: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_request_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_limit_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_vram_request_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_vram_limit_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrency_limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub priority: i32,
    #[serde(default)]
    pub queue_policy: QueuePolicy,
}

impl AdmissionRequest {
    /// True when the template/transition declared anything worth
    /// admitting against; undeclared work is admitted implicitly
    /// with no decision row (existing behavior preserved).
    pub fn is_declared(&self) -> bool {
        self.cpu_class.is_some()
            || self.memory_request_bytes.is_some()
            || self.memory_limit_bytes.is_some()
            || self.gpu_vram_request_bytes.is_some()
            || self.gpu_vram_limit_bytes.is_some()
            || self.provider_id.is_some()
            || self.model.is_some()
            || self.concurrency_limit.is_some()
    }
}

/// Hard limits + policy from the template/user. Hard limits are
/// never overridden by estimates or manual override.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdmissionPolicy {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hard_memory_limit_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hard_vram_limit_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrency: Option<u32>,
    #[serde(default = "default_true")]
    pub allow_queue: bool,
    /// Unknown/stale telemetry for a declared resource requires a
    /// user decision instead of admitting blind.
    #[serde(default = "default_true")]
    pub require_known_telemetry: bool,
    #[serde(default)]
    pub allowed_providers: Vec<String>,
    #[serde(default)]
    pub allowed_models: Vec<String>,
}

fn default_true() -> bool {
    true
}

impl Default for AdmissionPolicy {
    fn default() -> Self {
        Self {
            hard_memory_limit_bytes: None,
            hard_vram_limit_bytes: None,
            max_concurrency: None,
            allow_queue: true,
            require_known_telemetry: true,
            allowed_providers: Vec::new(),
            allowed_models: Vec::new(),
        }
    }
}

impl AdmissionPolicy {
    pub fn is_declared(&self) -> bool {
        self.hard_memory_limit_bytes.is_some()
            || self.hard_vram_limit_bytes.is_some()
            || self.max_concurrency.is_some()
            || !self.allowed_providers.is_empty()
            || !self.allowed_models.is_empty()
    }
}

/// Live capacity snapshot. `None` = unknown sensor, never zero.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Capacity {
    pub available_memory_bytes: Option<u64>,
    pub available_vram_bytes: Option<u64>,
    pub active_concurrency: u32,
    pub sampled_at_ms: Option<u64>,
    pub source: String,
    /// Telemetry older than this is stale.
    pub stale_after_ms: u64,
}

impl Capacity {
    pub fn unknown(source: &str) -> Self {
        Self {
            available_memory_bytes: None,
            available_vram_bytes: None,
            active_concurrency: 0,
            sampled_at_ms: None,
            source: source.to_string(),
            stale_after_ms: 10_000,
        }
    }
    pub fn is_stale(&self, now_ms: u64) -> bool {
        match self.sampled_at_ms {
            Some(sampled) => now_ms.saturating_sub(sampled) > self.stale_after_ms,
            None => true,
        }
    }
}

/// Historical estimate for one task class. Only produced with
/// >= 20 samples; confidence reflects count and dispersion.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Estimate {
    pub task_class: String,
    pub estimator_version: String,
    pub sample_count: usize,
    pub memory_p95_bytes: Option<u64>,
    pub memory_mean_bytes: Option<u64>,
    pub confidence: f64,
}

/// Build an estimate from historical peak-memory samples (bytes).
/// Returns `None` below 20 samples — no estimate is claimed.
pub fn estimate_memory(task_class: &str, samples: &[u64]) -> Option<Estimate> {
    if samples.len() < MIN_ESTIMATOR_SAMPLES {
        return None;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let p95_index = ((sorted.len() as f64 * 0.95).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    let mean = (samples.iter().map(|v| *v as f64).sum::<f64>() / samples.len() as f64) as u64;
    let variance = samples
        .iter()
        .map(|v| {
            let d = *v as f64 - mean as f64;
            d * d
        })
        .sum::<f64>()
        / samples.len() as f64;
    let cv = if mean > 0 {
        variance.sqrt() / mean as f64
    } else {
        1.0
    };
    // Confidence grows with count (saturating ~100) and shrinks
    // with coefficient of variation.
    let count_factor = (samples.len() as f64 / 100.0).min(1.0);
    let confidence = (0.4 + 0.6 * count_factor) / (1.0 + cv);
    Some(Estimate {
        task_class: task_class.to_string(),
        estimator_version: ESTIMATOR_VERSION.to_string(),
        sample_count: samples.len(),
        memory_p95_bytes: Some(sorted[p95_index]),
        memory_mean_bytes: Some(mean),
        confidence: confidence.clamp(0.0, 1.0),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdmissionOutcome {
    Admit,
    Queue,
    Reject,
    RequireUserDecision,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdmissionReason {
    pub code: String,
    pub detail: String,
}

fn reason(code: &str, detail: impl Into<String>) -> AdmissionReason {
    AdmissionReason {
        code: code.to_string(),
        detail: detail.into(),
    }
}

/// A decision plus every input that produced it, so the persisted
/// row is explainable and replay-deterministic (§15.19).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdmissionDecision {
    pub outcome: AdmissionOutcome,
    pub reasons: Vec<AdmissionReason>,
    pub request: AdmissionRequest,
    pub policy: AdmissionPolicy,
    pub capacity: Capacity,
    pub estimate: Option<Estimate>,
    /// Request after estimate fill-in (declared values unchanged).
    pub effective_memory_request_bytes: Option<u64>,
    pub effective_vram_request_bytes: Option<u64>,
    pub decided_at_ms: u64,
    /// True when a manual override may bypass this outcome.
    /// Hard-limit / capability rejections are never overridable.
    pub overridable: bool,
}

/// Evaluate admission. Pure and deterministic: same inputs, same
/// decision (replay test pins this).
pub fn evaluate(
    request: &AdmissionRequest,
    policy: &AdmissionPolicy,
    capacity: &Capacity,
    estimate: Option<&Estimate>,
    now_ms: u64,
) -> AdmissionDecision {
    let mut reasons = Vec::new();
    let mut effective_memory = request.memory_request_bytes;
    let mut estimate_used = None;
    if effective_memory.is_none() {
        if let Some(est) = estimate {
            if est.sample_count >= MIN_ESTIMATOR_SAMPLES
                && est.confidence >= MIN_ESTIMATE_CONFIDENCE
            {
                if let Some(p95) = est.memory_p95_bytes {
                    effective_memory = Some(p95);
                    estimate_used = Some(est.clone());
                    reasons.push(reason(
                        "estimate_applied",
                        format!(
                            "memory request estimated at p95 {p95} B from {} samples \
                             ({}, confidence {:.2})",
                            est.sample_count, est.estimator_version, est.confidence
                        ),
                    ));
                }
            } else {
                reasons.push(reason(
                    "estimate_below_confidence",
                    format!(
                        "estimate from {} samples at confidence {:.2} does not fill \
                         the request (needs >= {MIN_ESTIMATOR_SAMPLES} samples, \
                         confidence >= {MIN_ESTIMATE_CONFIDENCE})",
                        est.sample_count, est.confidence
                    ),
                ));
            }
        }
    }
    let effective_vram = request.gpu_vram_request_bytes;

    let decide = |outcome, reasons, overridable| AdmissionDecision {
        outcome,
        reasons,
        request: request.clone(),
        policy: policy.clone(),
        capacity: capacity.clone(),
        estimate: estimate_used.clone().or_else(|| estimate.cloned()),
        effective_memory_request_bytes: effective_memory,
        effective_vram_request_bytes: effective_vram,
        decided_at_ms: now_ms,
        overridable,
    };

    // Capability policy: provider/model constraints.
    if let Some(provider) = &request.provider_id {
        if !policy.allowed_providers.is_empty()
            && !policy.allowed_providers.iter().any(|p| p == provider)
        {
            reasons.push(reason(
                "provider_not_allowed",
                format!("provider {provider} not in allowed providers"),
            ));
            return decide(AdmissionOutcome::Reject, reasons, false);
        }
    }
    if let Some(model) = &request.model {
        if !policy.allowed_models.is_empty() && !policy.allowed_models.iter().any(|m| m == model) {
            reasons.push(reason(
                "model_not_allowed",
                format!("model {model} not in allowed models"),
            ));
            return decide(AdmissionOutcome::Reject, reasons, false);
        }
    }

    // Hard limits: declared request/limit and even an estimate may
    // never exceed them; no override.
    for (label, value, hard) in [
        (
            "memory request",
            effective_memory,
            policy.hard_memory_limit_bytes,
        ),
        (
            "memory limit",
            request.memory_limit_bytes,
            policy.hard_memory_limit_bytes,
        ),
        ("VRAM request", effective_vram, policy.hard_vram_limit_bytes),
        (
            "VRAM limit",
            request.gpu_vram_limit_bytes,
            policy.hard_vram_limit_bytes,
        ),
    ] {
        if let (Some(value), Some(hard)) = (value, hard) {
            if value > hard {
                reasons.push(reason(
                    "hard_limit_exceeded",
                    format!("{label} {value} B exceeds hard limit {hard} B"),
                ));
                return decide(AdmissionOutcome::Reject, reasons, false);
            }
        }
    }
    if let (Some(req), Some(limit)) = (effective_memory, request.memory_limit_bytes) {
        if req > limit {
            reasons.push(reason(
                "request_exceeds_limit",
                format!("memory request {req} B exceeds declared limit {limit} B"),
            ));
            return decide(AdmissionOutcome::Reject, reasons, false);
        }
    }

    let queue_or = |reasons: Vec<AdmissionReason>, code: &str, detail: String| {
        let mut reasons = reasons;
        reasons.push(reason(code, detail));
        match (policy.allow_queue, request.queue_policy) {
            (true, QueuePolicy::Queue) => decide(AdmissionOutcome::Queue, reasons, true),
            (_, QueuePolicy::RequireUserDecision) => {
                decide(AdmissionOutcome::RequireUserDecision, reasons, true)
            }
            _ => decide(AdmissionOutcome::Reject, reasons, true),
        }
    };

    // Concurrency.
    let concurrency_limit = [request.concurrency_limit, policy.max_concurrency]
        .into_iter()
        .flatten()
        .min();
    if let Some(limit) = concurrency_limit {
        if capacity.active_concurrency >= limit {
            return queue_or(
                reasons,
                "concurrency_full",
                format!(
                    "active concurrency {} at limit {limit}",
                    capacity.active_concurrency
                ),
            );
        }
    }

    // Telemetry freshness for declared resources.
    let stale = capacity.is_stale(now_ms);
    for (label, needed, available) in [
        ("memory", effective_memory, capacity.available_memory_bytes),
        ("VRAM", effective_vram, capacity.available_vram_bytes),
    ] {
        if let Some(needed) = needed {
            match available {
                None => {
                    if policy.require_known_telemetry {
                        reasons.push(reason(
                            "telemetry_unknown",
                            format!(
                                "{label} capacity unknown (source {}); \
                                 cannot admit {needed} B blind",
                                capacity.source
                            ),
                        ));
                        return decide(AdmissionOutcome::RequireUserDecision, reasons, true);
                    }
                    reasons.push(reason(
                        "telemetry_unknown_allowed",
                        format!("{label} capacity unknown; policy allows admission"),
                    ));
                }
                Some(available) => {
                    if stale && policy.require_known_telemetry {
                        reasons.push(reason(
                            "telemetry_stale",
                            format!(
                                "{label} capacity sample is stale \
                                 (sampled_at_ms {:?}, now {now_ms})",
                                capacity.sampled_at_ms
                            ),
                        ));
                        return decide(AdmissionOutcome::RequireUserDecision, reasons, true);
                    }
                    if needed > available {
                        return queue_or(
                            reasons,
                            "insufficient_capacity",
                            format!("{label} request {needed} B exceeds available {available} B"),
                        );
                    }
                }
            }
        }
    }

    reasons.push(reason(
        "admitted",
        "declared resources fit live capacity and policy",
    ));
    decide(AdmissionOutcome::Admit, reasons, false)
}

/// Queue ordering: higher priority first, then earlier decision.
pub fn queue_sort_key(decision: &AdmissionDecision) -> (std::cmp::Reverse<i32>, u64) {
    (
        std::cmp::Reverse(decision.request.priority),
        decision.decided_at_ms,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(memory: Option<u64>) -> AdmissionRequest {
        AdmissionRequest {
            task_class: "raxor.agent_task:default".into(),
            memory_request_bytes: memory,
            ..Default::default()
        }
    }
    fn capacity(memory: Option<u64>) -> Capacity {
        Capacity {
            available_memory_bytes: memory,
            available_vram_bytes: None,
            active_concurrency: 0,
            sampled_at_ms: Some(1_000),
            source: "test".into(),
            stale_after_ms: 10_000,
        }
    }

    #[test]
    fn admit_queue_reject_by_capacity_and_policy() {
        let policy = AdmissionPolicy::default();
        let d = evaluate(
            &request(Some(100)),
            &policy,
            &capacity(Some(1000)),
            None,
            2000,
        );
        assert_eq!(d.outcome, AdmissionOutcome::Admit);

        let d = evaluate(
            &request(Some(2000)),
            &policy,
            &capacity(Some(1000)),
            None,
            2000,
        );
        assert_eq!(d.outcome, AdmissionOutcome::Queue);
        assert_eq!(d.reasons.last().unwrap().code, "insufficient_capacity");
        assert!(d.overridable);

        let no_queue = AdmissionPolicy {
            allow_queue: false,
            ..Default::default()
        };
        let d = evaluate(
            &request(Some(2000)),
            &no_queue,
            &capacity(Some(1000)),
            None,
            2000,
        );
        assert_eq!(d.outcome, AdmissionOutcome::Reject);

        let mut req = request(Some(2000));
        req.queue_policy = QueuePolicy::RequireUserDecision;
        let d = evaluate(&req, &policy, &capacity(Some(1000)), None, 2000);
        assert_eq!(d.outcome, AdmissionOutcome::RequireUserDecision);
    }

    #[test]
    fn unknown_and_stale_telemetry_require_decision() {
        let policy = AdmissionPolicy::default();
        let d = evaluate(&request(Some(100)), &policy, &capacity(None), None, 2000);
        assert_eq!(d.outcome, AdmissionOutcome::RequireUserDecision);
        assert_eq!(d.reasons.last().unwrap().code, "telemetry_unknown");

        // Sampled at 1000, stale after 10s, now 20s.
        let d = evaluate(
            &request(Some(100)),
            &policy,
            &capacity(Some(1000)),
            None,
            20_000,
        );
        assert_eq!(d.outcome, AdmissionOutcome::RequireUserDecision);
        assert_eq!(d.reasons.last().unwrap().code, "telemetry_stale");

        let lax = AdmissionPolicy {
            require_known_telemetry: false,
            ..Default::default()
        };
        let d = evaluate(&request(Some(100)), &lax, &capacity(None), None, 2000);
        assert_eq!(d.outcome, AdmissionOutcome::Admit);
    }

    #[test]
    fn hard_limits_never_overridden_by_estimate() {
        let policy = AdmissionPolicy {
            hard_memory_limit_bytes: Some(500),
            ..Default::default()
        };
        let d = evaluate(
            &request(Some(600)),
            &policy,
            &capacity(Some(10_000)),
            None,
            2000,
        );
        assert_eq!(d.outcome, AdmissionOutcome::Reject);
        assert!(!d.overridable);
        // Estimate filling a missing request above the hard limit
        // also rejects; the estimate cannot raise the limit.
        let samples = vec![900u64; 30];
        let est = estimate_memory("cls", &samples).unwrap();
        let d = evaluate(
            &request(None),
            &policy,
            &capacity(Some(10_000)),
            Some(&est),
            2000,
        );
        assert_eq!(d.outcome, AdmissionOutcome::Reject);
        assert_eq!(d.reasons.last().unwrap().code, "hard_limit_exceeded");
    }

    #[test]
    fn estimator_needs_twenty_samples_and_confidence() {
        assert!(estimate_memory("cls", &vec![100; 19]).is_none());
        let est = estimate_memory("cls", &vec![100; 20]).unwrap();
        assert_eq!(est.sample_count, 20);
        assert_eq!(est.memory_p95_bytes, Some(100));
        assert_eq!(est.estimator_version, ESTIMATOR_VERSION);
        // Wildly dispersed samples: low confidence, does not fill.
        let mut samples: Vec<u64> = (0..20)
            .map(|i| if i % 2 == 0 { 10 } else { 10_000 })
            .collect();
        samples[0] = 10;
        let est = estimate_memory("cls", &samples).unwrap();
        assert!(
            est.confidence < MIN_ESTIMATE_CONFIDENCE,
            "{}",
            est.confidence
        );
        let d = evaluate(
            &request(None),
            &AdmissionPolicy::default(),
            &capacity(Some(1_000_000)),
            Some(&est),
            2000,
        );
        assert_eq!(d.effective_memory_request_bytes, None);
        assert!(d
            .reasons
            .iter()
            .any(|r| r.code == "estimate_below_confidence"));
    }

    #[test]
    fn concurrency_and_capability_policy() {
        let mut req = request(None);
        req.concurrency_limit = Some(2);
        let mut cap = capacity(Some(1000));
        cap.active_concurrency = 2;
        let d = evaluate(&req, &AdmissionPolicy::default(), &cap, None, 2000);
        assert_eq!(d.outcome, AdmissionOutcome::Queue);
        assert_eq!(d.reasons.last().unwrap().code, "concurrency_full");

        let mut req = request(None);
        req.provider_id = Some("other".into());
        let policy = AdmissionPolicy {
            allowed_providers: vec!["fake".into()],
            ..Default::default()
        };
        let d = evaluate(&req, &policy, &capacity(Some(1000)), None, 2000);
        assert_eq!(d.outcome, AdmissionOutcome::Reject);
        assert!(!d.overridable);
    }

    #[test]
    fn replay_is_deterministic_and_explainable() {
        let req = request(Some(2000));
        let policy = AdmissionPolicy::default();
        let cap = capacity(Some(1000));
        let a = evaluate(&req, &policy, &cap, None, 2000);
        let b = evaluate(&req, &policy, &cap, None, 2000);
        assert_eq!(a, b);
        // Persisted form round-trips with all inputs.
        let text = serde_json::to_string(&a).unwrap();
        let back: AdmissionDecision = serde_json::from_str(&text).unwrap();
        assert_eq!(back, a);
        assert!(!a.reasons.is_empty());
    }
}
