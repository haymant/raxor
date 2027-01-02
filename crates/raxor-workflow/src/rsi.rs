//! RSI coordinator core (docs/RSI-COORDINATOR.md).
//!
//! Deterministic, pure analysis of agent-run events: error
//! signature clustering, tool-cycle livelock detection, and
//! no-progress detection. Callers project chat/workflow events
//! into `RsiEvent`s and render/act on the `Verdict`. No model
//! call decides stuck/escalate; verdicts carry evidence.

use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq)]
pub enum RsiEvent {
    ToolCall { name: String },
    ToolError { name: String, error: String },
    FileChange { path: String },
    Verification { ok: bool },
    UserCorrection,
    FinalAnswer,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub enum Verdict {
    Progressing,
    #[default]
    Exploring,
    Stalled {
        reasons: Vec<String>,
    },
    Refuted {
        signature: String,
        count: usize,
    },
}

#[derive(Debug, Clone, Default)]
pub struct Analysis {
    pub verdict: Verdict,
    pub tool_calls: usize,
    pub file_changes: usize,
    pub verifications: usize,
    pub corrections: usize,
    pub top_signature: Option<(String, usize)>,
    pub cycles: Vec<(Vec<String>, usize)>,
    pub ledger: String,
}

/// Normalize an error into a cluster signature: strip paths,
/// hashes, numbers, quoted strings; keep the message skeleton.
pub fn error_signature(error: &str) -> String {
    let mut out = String::new();
    for tok in error.split_whitespace() {
        if tok.contains('/') || tok.contains('\\') {
            out.push_str("<path> ");
        } else if tok.chars().all(|c| c.is_ascii_hexdigit()) && tok.len() >= 8 {
            out.push_str("<hash> ");
        } else if tok.chars().any(|c| c.is_ascii_digit()) {
            let cleaned: String = tok
                .chars()
                .map(|c| if c.is_ascii_digit() { '#' } else { c })
                .collect();
            out.push_str(&cleaned);
            out.push(' ');
        } else {
            out.push_str(&tok.to_ascii_lowercase());
            out.push(' ');
        }
        if out.len() > 160 {
            break;
        }
    }
    out.trim().to_string()
}

fn signature_hash(sig: &str) -> String {
    // FNV-1a, deterministic across runs/platforms.
    let mut h: u64 = 0xcbf29ce484222325;
    for b in sig.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

pub fn analyze(events: &[RsiEvent]) -> Analysis {
    let mut a = Analysis::default();
    let mut sig_counts: HashMap<String, usize> = HashMap::new();
    let mut sig_after_change: HashMap<String, usize> = HashMap::new();
    let mut seen_change = false;
    let mut tools: Vec<String> = Vec::new();
    // Progress markers split the stream into segments; cycles
    // only count within a segment with no progress.
    let mut segment_tools: Vec<String> = Vec::new();
    let mut segments: Vec<Vec<String>> = Vec::new();

    for ev in events {
        match ev {
            RsiEvent::ToolCall { name } => {
                a.tool_calls += 1;
                tools.push(name.clone());
                segment_tools.push(name.clone());
            }
            RsiEvent::ToolError { name, error } => {
                a.tool_calls += 1;
                tools.push(name.clone());
                segment_tools.push(name.clone());
                let sig = signature_hash(&error_signature(error));
                *sig_counts.entry(sig.clone()).or_default() += 1;
                if seen_change {
                    *sig_after_change.entry(sig).or_default() += 1;
                }
            }
            RsiEvent::FileChange { .. } => {
                a.file_changes += 1;
                seen_change = true;
                segments.push(std::mem::take(&mut segment_tools));
            }
            RsiEvent::Verification { .. } => {
                a.verifications += 1;
                segments.push(std::mem::take(&mut segment_tools));
            }
            RsiEvent::UserCorrection => a.corrections += 1,
            RsiEvent::FinalAnswer => {}
        }
    }
    segments.push(segment_tools);

    if let Some((sig, count)) = sig_counts.iter().max_by_key(|(_, c)| *c) {
        a.top_signature = Some((sig.clone(), *count));
    }

    // Tool n-gram cycles within no-progress segments.
    let mut cycle_counts: HashMap<Vec<String>, usize> = HashMap::new();
    for seg in &segments {
        for n in 2..=4usize {
            if seg.len() < n * 3 {
                continue;
            }
            for w in seg.windows(n) {
                *cycle_counts.entry(w.to_vec()).or_default() += 1;
            }
        }
    }
    let mut cycles: Vec<(Vec<String>, usize)> =
        cycle_counts.into_iter().filter(|(_, c)| *c >= 3).collect();
    cycles.sort_by_key(|x| std::cmp::Reverse(x.1));
    cycles.truncate(3);
    a.cycles = cycles;

    // Verdict.
    let refuted = sig_after_change
        .iter()
        .find(|(_, c)| **c >= 2)
        .map(|(s, _c)| (s.clone(), sig_counts[s]));
    let mut reasons = Vec::new();
    if let Some((sig, count)) = &a.top_signature {
        if *count >= 3 {
            reasons.push(format!("error signature {sig} clustered {count} times"));
        }
    }
    for (cycle, count) in &a.cycles {
        reasons.push(format!(
            "tool cycle [{}] repeated {count} times with no \
             file change or verification between",
            cycle.join(" -> ")
        ));
    }
    if a.tool_calls >= 20 && a.file_changes == 0 && a.verifications == 0 {
        reasons.push(format!(
            "{} tool calls with no file change or verification",
            a.tool_calls
        ));
    }
    if a.corrections >= 2 {
        reasons.push(format!("{} user corrections", a.corrections));
    }

    a.verdict = if let Some((signature, count)) = refuted {
        Verdict::Refuted { signature, count }
    } else if !reasons.is_empty() {
        Verdict::Stalled { reasons }
    } else if a.file_changes > 0 || a.verifications > 0 {
        Verdict::Progressing
    } else {
        Verdict::Exploring
    };

    a.ledger = format!(
        "RSI ledger: {} tool calls, {} file changes, {} \
         verifications, {} corrections; top error signature {}; \
         verdict {:?}",
        a.tool_calls,
        a.file_changes,
        a.verifications,
        a.corrections,
        a.top_signature
            .as_ref()
            .map(|(s, c)| format!("{s} x{c}"))
            .unwrap_or_else(|| "none".into()),
        a.verdict,
    );
    a
}

impl Analysis {
    /// Minimum profile-strength bump Auto routing should apply.
    pub fn escalation_bump(&self) -> u8 {
        match self.verdict {
            Verdict::Refuted { .. } => 2,
            Verdict::Stalled { .. } => 1,
            _ => 0,
        }
    }
    pub fn is_stalled(&self) -> bool {
        matches!(
            self.verdict,
            Verdict::Stalled { .. } | Verdict::Refuted { .. }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(msg: &str) -> RsiEvent {
        RsiEvent::ToolError {
            name: "bash".into(),
            error: msg.into(),
        }
    }
    fn tool(name: &str) -> RsiEvent {
        RsiEvent::ToolCall { name: name.into() }
    }

    #[test]
    fn signature_normalizes_paths_and_numbers() {
        let a =
            error_signature("Error at /Users/x/node_modules/chunk-ABC123.js:1240 invalid element");
        let b = error_signature("Error at /home/y/deps/chunk-XYZ.js:99 invalid element");
        assert_eq!(a, b);
    }

    #[test]
    fn clustered_errors_stall() {
        let events: Vec<_> = (0..4)
            .map(|i| err(&format!("Resizable invalid element at /a/b{i}.js:{i}")))
            .collect();
        let a = analyze(&events);
        assert!(a.is_stalled(), "{:?}", a.verdict);
        assert_eq!(a.top_signature.unwrap().1, 4);
    }

    #[test]
    fn recurrence_after_fix_is_refuted() {
        let mut events = vec![err("boom at /x/a.js:1")];
        events.push(RsiEvent::FileChange {
            path: "a.js".into(),
        });
        events.push(err("boom at /y/b.js:2"));
        events.push(err("boom at /z/c.js:3"));
        let a = analyze(&events);
        assert!(
            matches!(a.verdict, Verdict::Refuted { .. }),
            "{:?}",
            a.verdict
        );
        assert_eq!(a.escalation_bump(), 2);
    }

    #[test]
    fn tool_cycle_livelock() {
        let mut events = Vec::new();
        for _ in 0..4 {
            events.push(tool("grep"));
            events.push(tool("bash"));
            events.push(tool("read"));
        }
        let a = analyze(&events);
        assert!(a.is_stalled(), "{:?}", a.verdict);
        assert!(!a.cycles.is_empty());
    }

    #[test]
    fn progress_resets_cycle() {
        let mut events = Vec::new();
        for _ in 0..4 {
            events.push(tool("grep"));
            events.push(tool("bash"));
            events.push(RsiEvent::FileChange {
                path: "x.rs".into(),
            });
            events.push(RsiEvent::Verification { ok: true });
        }
        let a = analyze(&events);
        assert_eq!(a.verdict, Verdict::Progressing);
    }

    #[test]
    fn no_progress_stalls() {
        let events: Vec<_> = (0..25).map(|i| tool(&format!("t{}", i % 7))).collect();
        assert!(analyze(&events).is_stalled());
    }
}

/// Knowledge utility/decay (docs/RSI-COORDINATOR.md): harness
/// knowledge compensates for a model generation and decays.
/// Definitions live in git (shareable); utility state lives in
/// DB (per-deployment measurement). Archive, never delete.
#[derive(Debug, Clone, PartialEq)]
pub struct KnowledgeEntry {
    pub id: String,
    pub kind: String,
    pub trigger: String,
    pub statement: String,
    pub test: String,
}

#[derive(Debug, Clone, Default)]
pub struct Utility {
    pub fired: u32,
    pub held_out: u32,
    pub helped: u32,
    pub not_helped: u32,
    pub archived: bool,
}

impl Utility {
    /// Beta posterior mean with decayed prior: starts 0.5,
    /// evidence moves it; model-scope change resets toward 0.5
    /// by halving counts (caller applies on scope change).
    pub fn score(&self) -> f64 {
        (1.0 + self.helped as f64) / (2.0 + self.helped as f64 + self.not_helped as f64)
    }
    pub fn samples(&self) -> u32 {
        self.helped + self.not_helped
    }
    /// Archive when proven unhelpful or never fires.
    pub fn should_archive(&self, episodes_since_fire: u32) -> bool {
        (self.samples() >= 8 && self.score() < 0.35) || episodes_since_fire >= 200
    }
    pub fn decay_for_new_model(&mut self) {
        self.helped /= 2;
        self.not_helped /= 2;
    }
}

/// Deterministic holdout: ~1 in 5 matching episodes withholds
/// the lesson so utility is measured, not assumed. Hash of
/// (entry, episode) — reproducible across deployments.
pub fn holdout(entry_id: &str, episode_id: &str) -> bool {
    let h = signature_hash(&format!("{entry_id}:{episode_id}"));
    u64::from_str_radix(&h[..8], 16)
        .unwrap_or(0)
        .is_multiple_of(5)
}

/// Parse a knowledge definition (simple key = "value" TOML
/// subset; definitions are git-versioned text).
pub fn parse_knowledge(toml: &str, statement: &str) -> Option<KnowledgeEntry> {
    let get = |key: &str| -> Option<String> {
        toml.lines().find_map(|line| {
            let (k, v) = line.split_once('=')?;
            if k.trim() == key {
                Some(v.trim().trim_matches('"').to_string())
            } else {
                None
            }
        })
    };
    Some(KnowledgeEntry {
        id: get("id")?,
        kind: get("kind").unwrap_or_else(|| "lesson".into()),
        trigger: get("trigger")?,
        statement: statement.trim().to_string(),
        test: get("test").unwrap_or_default(),
    })
}

pub fn matching<'a>(
    entries: &'a [KnowledgeEntry],
    signature_or_text: &str,
) -> Vec<&'a KnowledgeEntry> {
    let hay = signature_or_text.to_ascii_lowercase();
    entries
        .iter()
        .filter(|e| hay.contains(&e.trigger.to_ascii_lowercase()))
        .collect()
}

// ---------- task metrics, rollup, provider routing ----------
//
// Observability contract (docs/RSI-COORDINATOR.md): every leaf
// task (handler transition, agent task, delegate) may emit one
// TaskMetric; rollups aggregate leaf -> workflow -> conversation
// -> goal without inventing zeros (unknown stays None, coverage
// counts say how many leaves reported each field). The same
// records feed Beta/UCB provider statistics per task_kind, so
// ACP-vs-local-LLM preference for a task kind is measured, not
// asserted. Pure: callers persist/project, this decides.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const TASK_METRIC_SCHEMA: &str = "raxor.task-metric.v1";
/// Task kinds whose bottleneck is reasoning/extraction quality:
/// delegate to a free-quota ACP CLI when one is available.
pub const ACP_BOTTLENECK_KINDS: &[&str] = &[
    "extraction",
    "script",
    "review",
    "code",
    "research",
    "planning",
    "thesis",
];
/// Task kinds that must stay on local models (media generation /
/// local files / privacy + GPU locality); never ACP-delegated.
pub const LOCAL_ONLY_KINDS: &[&str] = &[
    "media",
    "tts",
    "asr",
    "image",
    "video",
    "embedding",
    "transcription",
];
/// Preferred ACP delegate providers, in tie-break order.
pub const ACP_DELEGATE_PREFERENCE: &[&str] = &["copilot", "opencode", "antigravity"];

pub fn normalize_task_kind(raw: &str) -> String {
    let k = raw.trim().to_ascii_lowercase().replace(['-', ' '], "_");
    match k.as_str() {
        "" => "general".into(),
        "extract" | "claims" | "claim_extraction" => "extraction".into(),
        "scripting" | "commentary" | "writing" => "script".into(),
        "qa" | "verification" | "verify" => "review".into(),
        "coding" | "implementation" => "code".into(),
        "audio" | "speech" => "tts".into(),
        "slides" | "render" | "rendering" => "media".into(),
        other => other.to_string(),
    }
}

/// Classify free text into a task_kind (deterministic keywords;
/// explicit task_kind from caller/handler always wins upstream).
pub fn classify_task_kind(text: &str) -> &'static str {
    let t = text.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| t.contains(w));
    if has(&[
        "tts",
        "text-to-speech",
        "voiceover",
        "narrate",
        "speech synthesis",
    ]) {
        "tts"
    } else if has(&["transcribe", "asr", "speech-to-text", "captions from audio"]) {
        "transcription"
    } else if has(&[
        "generate image",
        "image generation",
        "thumbnail",
        "illustration",
    ]) {
        "image"
    } else if has(&[
        "render video",
        "video generation",
        "slideshow",
        "mp4",
        "media",
    ]) {
        "media"
    } else if has(&[
        "extract claim",
        "extraction",
        "extract entit",
        "parse transcript",
    ]) {
        "extraction"
    } else if has(&["script", "commentary", "column", "draft the"]) {
        "script"
    } else if has(&["review", "audit", "qa ", "verify", "check quality"]) {
        "review"
    } else if has(&["thesis", "trading signal", "allocation"]) {
        "thesis"
    } else if has(&["research", "investigate", "compare", "study"]) {
        "research"
    } else if has(&["plan", "design", "architect"]) {
        "planning"
    } else if has(&["code", "implement", "fix", "refactor", "test"]) {
        "code"
    } else {
        "general"
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TaskMetric {
    #[serde(default = "default_metric_schema")]
    pub schema: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handler_key: Option<String>,
    /// Hash of the handler/transition contract the leaf ran under.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract_hash: Option<String>,
    pub task_kind: String,
    /// Finer taxonomy (modality/operation/buckets/language/
    /// domain/latency/quality); derived in normalized() when
    /// absent so old emitters still bucket.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dimensions: Option<TaskDimensions>,
    /// Stable bucket_key of dimensions (derived, stored).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bucket_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at_unix: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_specific: Option<TaskSpecificMetrics>,
    /// acp | llm | handler | delegate_acp | delegate_local
    pub provider_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// completed | failed | cancelled | unknown
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_wait_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_wait_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_amount: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_currency: Option<String>,
    /// Provider quota consumed by this leaf (e.g. premium
    /// requests), with the window the caller observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_used: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_remaining: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_limit: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_unit: Option<String>,
    /// 0..=1 quality score (QA pass, quote-verified ratio, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality_score: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qa_passed: Option<bool>,
    #[serde(default)]
    pub retries: u64,
    #[serde(default)]
    pub errors: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_class: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_rss_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vram_peak_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
}

fn default_metric_schema() -> String {
    TASK_METRIC_SCHEMA.into()
}

impl TaskMetric {
    pub fn normalized(mut self) -> Self {
        self.schema = TASK_METRIC_SCHEMA.into();
        self.task_kind = normalize_task_kind(&self.task_kind);
        let dims = self
            .dimensions
            .take()
            .unwrap_or_else(|| TaskDimensions {
                operation: self.task_kind.clone(),
                input_tokens_est: self.input_tokens,
                output_tokens_est: self.output_tokens,
                ..Default::default()
            })
            .normalized();
        self.task_specific = self.task_specific.take().map(|t| t.clamped());
        self.bucket_key = Some(dims.bucket_key());
        self.dimensions = Some(dims);
        if let Some(q) = self.quality_score {
            self.quality_score = Some(q.clamp(0.0, 1.0));
        }
        self
    }
    /// Reward for provider stats: quality when measured, else
    /// success=1 / failure=0; QA failure caps reward at 0.25.
    pub fn reward(&self) -> f64 {
        if self.status != "completed" {
            return 0.0;
        }
        let base = self.quality_score.unwrap_or(1.0);
        if self.qa_passed == Some(false) {
            base.min(0.25)
        } else {
            base
        }
    }
    pub fn effective_bucket_key(&self) -> String {
        if let Some(d) = &self.dimensions {
            return d.bucket_key();
        }
        if let Some(b) = &self.bucket_key {
            return b.clone();
        }
        self.clone().normalized().bucket_key.unwrap_or_default()
    }
    pub fn succeeded(&self) -> bool {
        self.status == "completed" && self.qa_passed != Some(false)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MetricRollup {
    pub level: String, // leaf|workflow|conversation|goal|provider|task_kind|total
    pub key: String,
    pub leaves: u64,
    pub completed: u64,
    pub failed: u64,
    pub duration_ms: Option<u64>,
    pub duration_reported: u64,
    pub queue_wait_ms: Option<u64>,
    pub approval_wait_ms: Option<u64>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    pub tokens_reported: u64,
    pub cost_by_currency: BTreeMap<String, f64>,
    pub quota_used_by_unit: BTreeMap<String, f64>,
    pub quality_mean: Option<f64>,
    pub quality_reported: u64,
    pub qa_passed: u64,
    pub qa_failed: u64,
    pub retries: u64,
    pub errors: u64,
    pub cpu_ms: Option<u64>,
    pub peak_rss_bytes: Option<u64>,
    pub gpu_ms: Option<u64>,
    pub vram_peak_bytes: Option<u64>,
    pub providers: BTreeMap<String, u64>,
    pub models: BTreeMap<String, u64>,
    pub task_kinds: BTreeMap<String, u64>,
    pub buckets: BTreeMap<String, u64>,
}

fn add_opt(acc: &mut Option<u64>, v: Option<u64>) {
    if let Some(v) = v {
        *acc = Some(acc.unwrap_or(0) + v);
    }
}
fn max_opt(acc: &mut Option<u64>, v: Option<u64>) {
    if let Some(v) = v {
        *acc = Some(acc.map_or(v, |a| a.max(v)));
    }
}

pub fn rollup(level: &str, key: &str, metrics: &[TaskMetric]) -> MetricRollup {
    let mut r = MetricRollup {
        level: level.into(),
        key: key.into(),
        ..Default::default()
    };
    let mut quality_sum = 0.0;
    for m in metrics {
        r.leaves += 1;
        match m.status.as_str() {
            "completed" => r.completed += 1,
            "failed" => r.failed += 1,
            _ => {}
        }
        if m.duration_ms.is_some() {
            r.duration_reported += 1;
        }
        add_opt(&mut r.duration_ms, m.duration_ms);
        add_opt(&mut r.queue_wait_ms, m.queue_wait_ms);
        add_opt(&mut r.approval_wait_ms, m.approval_wait_ms);
        if m.input_tokens.is_some() || m.output_tokens.is_some() {
            r.tokens_reported += 1;
        }
        add_opt(&mut r.input_tokens, m.input_tokens);
        add_opt(&mut r.output_tokens, m.output_tokens);
        add_opt(&mut r.cached_tokens, m.cached_tokens);
        if let Some(c) = m.cost_amount {
            *r.cost_by_currency
                .entry(m.cost_currency.clone().unwrap_or_else(|| "unknown".into()))
                .or_default() += c;
        }
        if let Some(q) = m.quota_used {
            *r.quota_used_by_unit
                .entry(m.quota_unit.clone().unwrap_or_else(|| "requests".into()))
                .or_default() += q;
        }
        if let Some(q) = m.quality_score {
            quality_sum += q;
            r.quality_reported += 1;
        }
        match m.qa_passed {
            Some(true) => r.qa_passed += 1,
            Some(false) => r.qa_failed += 1,
            None => {}
        }
        r.retries += m.retries;
        r.errors += m.errors;
        add_opt(&mut r.cpu_ms, m.cpu_ms);
        max_opt(&mut r.peak_rss_bytes, m.peak_rss_bytes);
        add_opt(&mut r.gpu_ms, m.gpu_ms);
        max_opt(&mut r.vram_peak_bytes, m.vram_peak_bytes);
        let provider = m
            .provider_id
            .clone()
            .unwrap_or_else(|| m.provider_kind.clone());
        *r.providers.entry(provider).or_default() += 1;
        if let Some(model) = &m.model {
            *r.models.entry(model.clone()).or_default() += 1;
        }
        *r.task_kinds.entry(m.task_kind.clone()).or_default() += 1;
        *r.buckets.entry(m.effective_bucket_key()).or_default() += 1;
    }
    if r.quality_reported > 0 {
        r.quality_mean = Some(quality_sum / r.quality_reported as f64);
    }
    r
}

/// Hierarchical rollup: leaf rows are the metrics themselves;
/// each parent level groups by its id (leaves without that id
/// are counted in `total` only, never silently attributed).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HierarchicalRollup {
    pub total: MetricRollup,
    pub by_workflow: Vec<MetricRollup>,
    pub by_conversation: Vec<MetricRollup>,
    pub by_goal: Vec<MetricRollup>,
    pub by_task_kind: Vec<MetricRollup>,
    pub by_provider: Vec<MetricRollup>,
    pub by_bucket: Vec<MetricRollup>,
}

fn group_rollups(
    level: &str,
    metrics: &[TaskMetric],
    key_of: impl Fn(&TaskMetric) -> Option<String>,
) -> Vec<MetricRollup> {
    let mut groups: BTreeMap<String, Vec<TaskMetric>> = BTreeMap::new();
    for m in metrics {
        if let Some(k) = key_of(m) {
            groups.entry(k).or_default().push(m.clone());
        }
    }
    groups.iter().map(|(k, v)| rollup(level, k, v)).collect()
}

pub fn hierarchical_rollup(metrics: &[TaskMetric]) -> HierarchicalRollup {
    HierarchicalRollup {
        total: rollup("total", "all", metrics),
        by_workflow: group_rollups("workflow", metrics, |m| m.workflow_run_id.clone()),
        by_conversation: group_rollups("conversation", metrics, |m| m.conversation_id.clone()),
        by_goal: group_rollups("goal", metrics, |m| m.goal_id.clone()),
        by_task_kind: group_rollups("task_kind", metrics, |m| Some(m.task_kind.clone())),
        by_bucket: group_rollups("bucket", metrics, |m| Some(m.effective_bucket_key())),
        by_provider: group_rollups("provider", metrics, |m| {
            Some(
                m.provider_id
                    .clone()
                    .unwrap_or_else(|| m.provider_kind.clone()),
            )
        }),
    }
}

/// Beta/UCB provider statistics for one (task_kind, provider).
/// Reward-weighted: alpha += reward, beta += 1-reward, so a
/// 0.8-quality completion is partial evidence, not a full win.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderStats {
    pub task_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bucket_key: Option<String>,
    pub provider_id: String,
    pub provider_kind: String,
    pub samples: u64,
    pub successes: u64,
    pub failures: u64,
    pub alpha: f64,
    pub beta: f64,
    pub beta_mean: f64,
    pub ucb: f64,
    pub mean_duration_ms: Option<f64>,
    pub mean_quality: Option<f64>,
    pub mean_cost: Option<f64>,
    pub quota_used: f64,
    pub retries: u64,
    pub errors: u64,
}

pub fn provider_stats(metrics: &[TaskMetric]) -> Vec<ProviderStats> {
    let total = metrics.len().max(1) as f64;
    let mut groups: BTreeMap<(String, String), Vec<&TaskMetric>> = BTreeMap::new();
    for m in metrics {
        let provider = m
            .provider_id
            .clone()
            .unwrap_or_else(|| m.provider_kind.clone());
        groups
            .entry((m.task_kind.clone(), provider))
            .or_default()
            .push(m);
    }
    let mut out: Vec<ProviderStats> = groups
        .into_iter()
        .map(|((task_kind, provider_id), ms)| {
            let (mut alpha, mut beta) = (1.0, 1.0);
            let (mut dur, mut dur_n, mut qual, mut qual_n, mut cost, mut cost_n) =
                (0.0, 0u64, 0.0, 0u64, 0.0, 0u64);
            let mut s = ProviderStats {
                task_kind,
                bucket_key: None,
                provider_id,
                provider_kind: ms[0].provider_kind.clone(),
                samples: ms.len() as u64,
                successes: 0,
                failures: 0,
                alpha: 0.0,
                beta: 0.0,
                beta_mean: 0.0,
                ucb: 0.0,
                mean_duration_ms: None,
                mean_quality: None,
                mean_cost: None,
                quota_used: 0.0,
                retries: 0,
                errors: 0,
            };
            for m in &ms {
                let reward = m.reward();
                alpha += reward;
                beta += 1.0 - reward;
                if m.succeeded() {
                    s.successes += 1;
                } else {
                    s.failures += 1;
                }
                if let Some(d) = m.duration_ms {
                    dur += d as f64;
                    dur_n += 1;
                }
                if let Some(q) = m.quality_score {
                    qual += q;
                    qual_n += 1;
                }
                if let Some(c) = m.cost_amount {
                    cost += c;
                    cost_n += 1;
                }
                s.quota_used += m.quota_used.unwrap_or(0.0);
                s.retries += m.retries;
                s.errors += m.errors;
            }
            s.alpha = alpha;
            s.beta = beta;
            s.beta_mean = alpha / (alpha + beta);
            // UCB1 exploration bonus over this task_kind's pulls.
            let kind_total: f64 = metrics
                .iter()
                .filter(|m| m.task_kind == s.task_kind)
                .count()
                .max(1) as f64;
            let _ = total;
            s.ucb = s.beta_mean
                + (2.0 * kind_total.ln().max(0.0) / s.samples.max(1) as f64).sqrt() * 0.25;
            s.mean_duration_ms = (dur_n > 0).then(|| dur / dur_n as f64);
            s.mean_quality = (qual_n > 0).then(|| qual / qual_n as f64);
            s.mean_cost = (cost_n > 0).then(|| cost / cost_n as f64);
            s
        })
        .collect();
    out.sort_by(|a, b| {
        a.task_kind.cmp(&b.task_kind).then(
            b.ucb
                .partial_cmp(&a.ucb)
                .unwrap_or(std::cmp::Ordering::Equal),
        )
    });
    out
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DelegateDecision {
    pub task_kind: String,
    /// acp | local
    pub target: String,
    pub provider_id: Option<String>,
    pub reason: String,
    pub evidence: String,
}

/// Delegate policy: bottleneck kinds go to the best available
/// ACP provider (UCB among available, preference tie-break;
/// unexplored preferred providers get an exploration prior),
/// media/local-only and light kinds stay on the local LLM.
/// `available_acp` must already exclude quota-cooled/disabled
/// providers — availability is the caller's measured fact.
pub fn delegate_decision(
    task_kind: &str,
    available_acp: &[String],
    stats: &[ProviderStats],
) -> DelegateDecision {
    let kind = normalize_task_kind(task_kind);
    if LOCAL_ONLY_KINDS.contains(&kind.as_str()) {
        return DelegateDecision {
            task_kind: kind,
            target: "local".into(),
            provider_id: None,
            reason: "media/local-only task kind stays on local models".into(),
            evidence: "policy: LOCAL_ONLY_KINDS".into(),
        };
    }
    if !ACP_BOTTLENECK_KINDS.contains(&kind.as_str()) {
        return DelegateDecision {
            task_kind: kind,
            target: "local".into(),
            provider_id: None,
            reason: "light/general task: local LLM is less intensive".into(),
            evidence: "policy: not an ACP bottleneck kind".into(),
        };
    }
    if available_acp.is_empty() {
        return DelegateDecision {
            task_kind: kind,
            target: "local".into(),
            provider_id: None,
            reason: "no ACP provider available (absent/disabled/quota-cooled); local fallback"
                .into(),
            evidence: "availability: none".into(),
        };
    }
    // Score: measured UCB when sampled; otherwise exploration
    // prior by preference order (copilot > opencode > agy > rest).
    let score = |provider: &str| -> (f64, String) {
        if let Some(s) = stats
            .iter()
            .find(|s| s.task_kind == kind && s.provider_id == provider)
        {
            (
                s.ucb,
                format!(
                    "ucb={:.3} beta_mean={:.3} samples={} ok={} fail={}",
                    s.ucb, s.beta_mean, s.samples, s.successes, s.failures
                ),
            )
        } else {
            let rank = ACP_DELEGATE_PREFERENCE
                .iter()
                .position(|p| *p == provider)
                .unwrap_or(ACP_DELEGATE_PREFERENCE.len());
            (
                0.75 - 0.05 * rank as f64,
                format!("unexplored; preference rank {rank}"),
            )
        }
    };
    let mut ranked: Vec<(String, f64, String)> = available_acp
        .iter()
        .map(|p| {
            let (s, e) = score(p);
            (p.clone(), s, e)
        })
        .collect();
    ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    let (provider, _score, evidence) = ranked.remove(0);
    DelegateDecision {
        task_kind: kind,
        target: "acp".into(),
        provider_id: Some(provider.clone()),
        reason: format!(
            "bottleneck kind delegated to ACP {provider}; local LLM kept for light/media work"
        ),
        evidence,
    }
}

// ---------- finer task taxonomy, capability registry, routing ----------
//
// task_kind alone conflates a 200-token extraction with a
// 60k-token one, and an English draft script with a zh
// broadcast-quality one. Dimensions split every leaf along
// modality / operation / input+context+output buckets /
// language / domain / latency / quality tier; the bucket_key
// is the stable grouping for metrics rollup, provider stats
// and RSI learned overrides. Routing = editable policy table
// (defaults below) filtered by a capability registry, then
// adjusted by decayed evidence — never the reverse: learned
// overrides cannot break local-only modalities, capability
// limits, availability, or an explicit user rule.

pub const TAXONOMY_SCHEMA: &str = "raxor.task-taxonomy.v1";
pub const ROUTING_POLICY_SCHEMA: &str = "raxor.routing-policy.v1";
pub const MODALITIES: &[&str] = &[
    "text_to_text",
    "text_to_image",
    "text_to_video",
    "text_to_tts",
    "audio_to_text",
    "text_to_embedding",
    "image_to_text",
    "audio_to_audio",
    "deterministic",
];
pub const OPERATIONS: &[&str] = &[
    "extraction",
    "script",
    "review",
    "thesis",
    "code",
    "research",
    "planning",
    "general",
    "media",
    "tts",
    "asr",
    "image",
    "video",
    "embedding",
    "handler",
];
pub const SIZE_BUCKETS: &[&str] = &["xs", "s", "m", "l", "xl", "unknown"];
pub const QUALITY_TIERS: &[&str] = &["draft", "standard", "high", "critical"];
pub const LATENCY_TIERS: &[&str] = &["interactive", "standard", "batch"];

fn norm_enum(raw: &str, allowed: &[&str], fallback: &str) -> String {
    let k = raw
        .trim()
        .to_ascii_lowercase()
        .replace(['-', ' ', '>'], "_")
        .replace("__", "_");
    let k = match k.as_str() {
        "text_text" => "text_to_text".into(),
        "tts" if allowed == MODALITIES => "text_to_tts".into(),
        "asr" | "transcription" if allowed == MODALITIES => "audio_to_text".into(),
        "image" if allowed == MODALITIES => "text_to_image".into(),
        "video" if allowed == MODALITIES => "text_to_video".into(),
        "embedding" if allowed == MODALITIES => "text_to_embedding".into(),
        other => other.to_string(),
    };
    if allowed.contains(&k.as_str()) {
        k
    } else {
        fallback.into()
    }
}
pub fn quality_rank(tier: &str) -> u8 {
    QUALITY_TIERS.iter().position(|t| *t == tier).unwrap_or(1) as u8
}
/// Input/context token buckets: xs<1k s<4k m<16k l<64k xl>=64k.
pub fn input_bucket(tokens: Option<u64>) -> &'static str {
    match tokens {
        None => "unknown",
        Some(n) if n < 1_000 => "xs",
        Some(n) if n < 4_000 => "s",
        Some(n) if n < 16_000 => "m",
        Some(n) if n < 64_000 => "l",
        Some(_) => "xl",
    }
}
/// Output token buckets: xs<256 s<1k m<4k l<16k xl>=16k.
pub fn output_bucket(tokens: Option<u64>) -> &'static str {
    match tokens {
        None => "unknown",
        Some(n) if n < 256 => "xs",
        Some(n) if n < 1_000 => "s",
        Some(n) if n < 4_000 => "m",
        Some(n) if n < 16_000 => "l",
        Some(_) => "xl",
    }
}
/// Rough token estimate when no tokenizer ran: CJK ~1 tok/char,
/// other text ~4 chars/tok. Estimate, labelled as such upstream.
pub fn estimate_tokens(text: &str) -> u64 {
    let (mut cjk, mut other) = (0u64, 0u64);
    for c in text.chars() {
        if ('\u{4e00}'..='\u{9fff}').contains(&c) {
            cjk += 1;
        } else {
            other += 1;
        }
    }
    cjk + other.div_ceil(4)
}
pub fn detect_language(text: &str) -> &'static str {
    let total = text.chars().filter(|c| c.is_alphabetic()).count().max(1);
    let cjk = text
        .chars()
        .filter(|c| ('\u{4e00}'..='\u{9fff}').contains(c))
        .count();
    if cjk * 2 > total {
        "zh"
    } else if cjk * 10 > total {
        "mixed"
    } else {
        "en"
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskDimensions {
    #[serde(default = "d_modality")]
    pub modality: String,
    #[serde(default = "d_operation")]
    pub operation: String,
    #[serde(default = "d_unknown")]
    pub input_bucket: String,
    /// Context the task needs available (input + headroom).
    #[serde(default = "d_unknown")]
    pub context_bucket: String,
    #[serde(default = "d_unknown")]
    pub output_bucket: String,
    #[serde(default = "d_unknown")]
    pub language: String,
    #[serde(default = "d_general")]
    pub domain: String,
    #[serde(default = "d_standard")]
    pub latency_tier: String,
    #[serde(default = "d_standard")]
    pub quality_tier: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens_est: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens_est: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_tokens_req: Option<u64>,
}
fn d_modality() -> String {
    "text_to_text".into()
}
fn d_operation() -> String {
    "general".into()
}
fn d_unknown() -> String {
    "unknown".into()
}
fn d_general() -> String {
    "general".into()
}
fn d_standard() -> String {
    "standard".into()
}
impl Default for TaskDimensions {
    fn default() -> Self {
        Self {
            modality: d_modality(),
            operation: d_operation(),
            input_bucket: d_unknown(),
            context_bucket: d_unknown(),
            output_bucket: d_unknown(),
            language: d_unknown(),
            domain: d_general(),
            latency_tier: d_standard(),
            quality_tier: d_standard(),
            input_tokens_est: None,
            output_tokens_est: None,
            context_tokens_req: None,
        }
    }
}
impl TaskDimensions {
    pub fn normalized(mut self) -> Self {
        self.operation = normalize_task_kind(&self.operation);
        self.modality = norm_enum(&self.modality, MODALITIES, "text_to_text");
        if self.modality == "text_to_text" {
            self.modality = match self.operation.as_str() {
                "tts" => "text_to_tts",
                "asr" | "transcription" => "audio_to_text",
                "image" => "text_to_image",
                "video" | "media" => "text_to_video",
                "embedding" => "text_to_embedding",
                "handler" => "deterministic",
                _ => "text_to_text",
            }
            .into();
        }
        if self.input_bucket == "unknown" {
            self.input_bucket = input_bucket(self.input_tokens_est).into();
        }
        if self.context_tokens_req.is_none() {
            self.context_tokens_req = self.input_tokens_est.map(|n| n + n / 4 + 1024);
        }
        if self.context_bucket == "unknown" {
            self.context_bucket = input_bucket(self.context_tokens_req).into();
        }
        if self.output_bucket == "unknown" {
            self.output_bucket = output_bucket(self.output_tokens_est).into();
        }
        for b in [
            &mut self.input_bucket,
            &mut self.context_bucket,
            &mut self.output_bucket,
        ] {
            *b = norm_enum(b, SIZE_BUCKETS, "unknown");
        }
        self.language = match self.language.trim().to_ascii_lowercase().as_str() {
            "zh" | "zh-cn" | "chinese" | "mandarin" => "zh".into(),
            "en" | "english" => "en".into(),
            "mixed" => "mixed".into(),
            "" | "unknown" => "unknown".into(),
            other => other.chars().take(8).collect(),
        };
        self.domain = {
            let d = self
                .domain
                .trim()
                .to_ascii_lowercase()
                .replace(['-', ' '], "_");
            if d.is_empty() {
                "general".into()
            } else {
                d.chars().take(32).collect()
            }
        };
        self.latency_tier = norm_enum(&self.latency_tier, LATENCY_TIERS, "standard");
        self.quality_tier = norm_enum(&self.quality_tier, QUALITY_TIERS, "standard");
        self
    }
    /// Stable grouping key, e.g.
    /// `text_to_text/extraction/in:l|ctx:l|out:m|lang:en|dom:finance|lat:batch|q:high`
    pub fn bucket_key(&self) -> String {
        let d = self.clone().normalized();
        format!(
            "{}/{}|in:{}|ctx:{}|out:{}|lang:{}|dom:{}|lat:{}|q:{}",
            d.modality,
            d.operation,
            d.input_bucket,
            d.context_bucket,
            d.output_bucket,
            d.language,
            d.domain,
            d.latency_tier,
            d.quality_tier
        )
    }
    pub fn is_local_only(&self) -> bool {
        matches!(
            self.modality.as_str(),
            "text_to_tts"
                | "audio_to_text"
                | "text_to_image"
                | "text_to_video"
                | "text_to_embedding"
                | "audio_to_audio"
                | "deterministic"
        ) || LOCAL_ONLY_KINDS.contains(&self.operation.as_str())
    }
}

/// Deterministic classification from text + optional hints.
/// Explicit hint fields (handler/caller) win over keywords.
pub fn classify_dimensions(
    text: &str,
    task_kind_hint: Option<&str>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
) -> TaskDimensions {
    let t = text.to_ascii_lowercase();
    let has = |w: &[&str]| w.iter().any(|x| t.contains(x));
    let operation = task_kind_hint
        .map(normalize_task_kind)
        .filter(|k| k != "general")
        .unwrap_or_else(|| classify_task_kind(text).into());
    let in_est = input_tokens.or_else(|| {
        if text.is_empty() {
            None
        } else {
            Some(estimate_tokens(text))
        }
    });
    let domain = if has(&[
        "stock",
        "trading",
        "allocation",
        "portfolio",
        "earnings",
        "market",
        "finance",
        "投资",
        "股票",
        "财报",
    ]) {
        "finance"
    } else if has(&["code", "rust", "typescript", "bug", "refactor", "代码"]) {
        "code"
    } else if has(&[
        "video",
        "podcast",
        "commentary",
        "youtube",
        "wechat",
        "视频",
        "播客",
    ]) {
        "media"
    } else if has(&["patient", "rehab", "clinical", "康复"]) {
        "health"
    } else {
        "general"
    };
    let quality_tier = if has(&["critical", "must be exact", "publish", "broadcast", "生产"]) {
        "high"
    } else if has(&["draft", "rough", "quick sketch"]) {
        "draft"
    } else {
        "standard"
    };
    let latency_tier = if has(&["urgent", "asap", "immediately", "interactive"]) {
        "interactive"
    } else if has(&["batch", "overnight", "background"]) {
        "batch"
    } else {
        "standard"
    };
    TaskDimensions {
        operation,
        domain: domain.into(),
        quality_tier: quality_tier.into(),
        latency_tier: latency_tier.into(),
        language: if text.is_empty() {
            "unknown".into()
        } else {
            detect_language(text).into()
        },
        input_tokens_est: in_est,
        output_tokens_est: output_tokens,
        ..Default::default()
    }
    .normalized()
}

// ----- capability registry -----
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderCapability {
    pub provider_id: String,
    /// acp | llm | media_local | handler
    pub provider_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub modalities: Vec<String>,
    /// Empty = all operations.
    #[serde(default)]
    pub operations: Vec<String>,
    /// Empty = all languages.
    #[serde(default)]
    pub languages: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_context_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    /// Measured/declared throughput; None = unknown, never invented.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub throughput_tok_s: Option<f64>,
    /// Highest quality tier this provider is trusted for.
    #[serde(default = "d_standard")]
    pub quality_tier: String,
    #[serde(default = "d_standard")]
    pub latency_tier: String,
    #[serde(default)]
    pub local_only: bool,
    #[serde(default = "d_true")]
    pub enabled: bool,
}
fn d_true() -> bool {
    true
}
impl ProviderCapability {
    /// Ok(()) or the exclusion reason (evidence, not silence).
    pub fn eligibility(&self, d: &TaskDimensions) -> Result<(), String> {
        if !self.enabled {
            return Err("disabled in capability registry".into());
        }
        if !self.modalities.is_empty() && !self.modalities.contains(&d.modality) {
            return Err(format!("modality {} not supported", d.modality));
        }
        if !self.operations.is_empty() && !self.operations.contains(&d.operation) {
            return Err(format!("operation {} not supported", d.operation));
        }
        if !self.languages.is_empty()
            && d.language != "unknown"
            && !self.languages.contains(&d.language)
        {
            return Err(format!("language {} not supported", d.language));
        }
        if let (Some(max), Some(req)) = (self.max_context_tokens, d.context_tokens_req) {
            if req > max {
                return Err(format!("context {req} > max {max}"));
            }
        }
        if let (Some(max), Some(req)) = (self.max_output_tokens, d.output_tokens_est) {
            if req > max {
                return Err(format!("output {req} > max {max}"));
            }
        }
        if quality_rank(&self.quality_tier) < quality_rank(&d.quality_tier) {
            return Err(format!(
                "quality tier {} < required {}",
                self.quality_tier, d.quality_tier
            ));
        }
        Ok(())
    }
}
fn cap(
    id: &str,
    kind: &str,
    mods: &[&str],
    ctx: Option<u64>,
    q: &str,
    local: bool,
) -> ProviderCapability {
    ProviderCapability {
        provider_id: id.into(),
        provider_kind: kind.into(),
        model: None,
        modalities: mods.iter().map(|s| s.to_string()).collect(),
        operations: vec![],
        languages: vec![],
        max_context_tokens: ctx,
        max_output_tokens: None,
        throughput_tok_s: None,
        quality_tier: q.into(),
        latency_tier: "standard".into(),
        local_only: local,
        enabled: true,
    }
}
/// Defaults are declarations to edit, not measurements:
/// throughput stays None until a leaf metric observes it.
pub fn default_capabilities() -> Vec<ProviderCapability> {
    vec![
        cap(
            "copilot",
            "acp",
            &["text_to_text", "image_to_text"],
            Some(128_000),
            "critical",
            false,
        ),
        cap(
            "opencode",
            "acp",
            &["text_to_text"],
            Some(128_000),
            "high",
            false,
        ),
        cap(
            "antigravity",
            "acp",
            &["text_to_text", "image_to_text"],
            Some(128_000),
            "high",
            false,
        ),
        cap(
            "local",
            "llm",
            &["text_to_text"],
            Some(32_000),
            "standard",
            true,
        ),
        cap(
            "local_llm",
            "llm",
            &["text_to_text"],
            Some(32_000),
            "standard",
            true,
        ),
        cap(
            "media_local",
            "media_local",
            &[
                "text_to_tts",
                "audio_to_text",
                "text_to_image",
                "text_to_video",
                "text_to_embedding",
                "audio_to_audio",
            ],
            None,
            "high",
            true,
        ),
    ]
}

// ----- routing policy table -----
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoutingRule {
    pub id: String,
    /// default | user — user rules outrank learned overrides.
    #[serde(default = "d_default_src")]
    pub source: String,
    #[serde(default = "d_true")]
    pub enabled: bool,
    #[serde(default)]
    pub priority: i64,
    /// Owner-pinned assignment; outranks learned overrides.
    #[serde(default)]
    pub pinned: bool,
    // Match fields: None = wildcard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modality: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_bucket: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality_tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_tier: Option<String>,
    /// acp | local
    pub target: String,
    #[serde(default)]
    pub preferred_providers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}
impl Default for RoutingRule {
    fn default() -> Self {
        Self {
            id: String::new(),
            source: d_default_src(),
            enabled: true,
            priority: 0,
            pinned: false,
            modality: None,
            operation: None,
            input_bucket: None,
            language: None,
            domain: None,
            quality_tier: None,
            latency_tier: None,
            target: "local".into(),
            preferred_providers: vec![],
            note: None,
        }
    }
}
fn d_default_src() -> String {
    "default".into()
}
impl RoutingRule {
    fn specificity(&self) -> usize {
        [
            &self.modality,
            &self.operation,
            &self.input_bucket,
            &self.language,
            &self.domain,
            &self.quality_tier,
            &self.latency_tier,
        ]
        .iter()
        .filter(|f| f.is_some())
        .count()
    }
    fn matches(&self, d: &TaskDimensions) -> bool {
        let eq = |f: &Option<String>, v: &str| f.as_deref().map_or(true, |x| x == v);
        self.enabled
            && eq(&self.modality, &d.modality)
            && eq(&self.operation, &d.operation)
            && eq(&self.input_bucket, &d.input_bucket)
            && eq(&self.language, &d.language)
            && eq(&self.domain, &d.domain)
            && eq(&self.quality_tier, &d.quality_tier)
            && eq(&self.latency_tier, &d.latency_tier)
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoutingPolicy {
    #[serde(default = "d_policy_schema")]
    pub schema: String,
    #[serde(default)]
    pub rules: Vec<RoutingRule>,
    #[serde(default)]
    pub capabilities: Vec<ProviderCapability>,
    /// Min effective samples / confidence for a learned override.
    #[serde(default = "d_min_samples")]
    pub learned_min_effective_samples: f64,
    #[serde(default = "d_min_conf")]
    pub learned_min_confidence: f64,
    /// Evidence half-life in days for decay.
    #[serde(default = "d_half_life")]
    pub learned_half_life_days: f64,
    #[serde(default)]
    pub learned_resets: Vec<LearnedReset>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LearnedReset {
    pub bucket_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    pub reset_at_unix: i64,
}
fn d_policy_schema() -> String {
    ROUTING_POLICY_SCHEMA.into()
}
fn d_min_samples() -> f64 {
    5.0
}
fn d_min_conf() -> f64 {
    0.35
}
fn d_half_life() -> f64 {
    30.0
}
impl Default for RoutingPolicy {
    fn default() -> Self {
        default_routing_policy()
    }
}

fn rule(
    id: &str,
    op: Option<&str>,
    input: Option<&str>,
    lang: Option<&str>,
    quality: Option<&str>,
    target: &str,
    pref: &[&str],
    note: &str,
) -> RoutingRule {
    RoutingRule {
        id: id.into(),
        source: "default".into(),
        enabled: true,
        priority: 0,
        pinned: false,
        modality: None,
        operation: op.map(str::to_string),
        input_bucket: input.map(str::to_string),
        language: lang.map(str::to_string),
        domain: None,
        quality_tier: quality.map(str::to_string),
        latency_tier: None,
        target: target.into(),
        preferred_providers: pref.iter().map(|s| s.to_string()).collect(),
        note: Some(note.into()),
    }
}
pub fn default_routing_policy() -> RoutingPolicy {
    let acp = &["copilot", "opencode", "antigravity"][..];
    let mut rules = vec![
        // Media/embedding/deterministic: local by modality (also
        // hard-enforced in resolve_route, rule is documentation).
        RoutingRule {
            modality: Some("text_to_tts".into()),
            ..rule(
                "media-tts-local",
                None,
                None,
                None,
                None,
                "local",
                &["media_local"],
                "TTS stays on local Mac models",
            )
        },
        RoutingRule {
            modality: Some("audio_to_text".into()),
            ..rule(
                "media-asr-local",
                None,
                None,
                None,
                None,
                "local",
                &["media_local"],
                "ASR stays local",
            )
        },
        RoutingRule {
            modality: Some("text_to_image".into()),
            ..rule(
                "media-image-local",
                None,
                None,
                None,
                None,
                "local",
                &["media_local"],
                "image gen stays local",
            )
        },
        RoutingRule {
            modality: Some("text_to_video".into()),
            ..rule(
                "media-video-local",
                None,
                None,
                None,
                None,
                "local",
                &["media_local"],
                "video gen stays local",
            )
        },
        RoutingRule {
            modality: Some("text_to_embedding".into()),
            ..rule(
                "embedding-local",
                None,
                None,
                None,
                None,
                "local",
                &["media_local"],
                "embeddings stay local",
            )
        },
        // Extraction by size: short is cheap locally, med/long is
        // the reasoning bottleneck ACP quota is for.
        rule(
            "extraction-xs-local",
            Some("extraction"),
            Some("xs"),
            None,
            None,
            "local",
            &["local"],
            "short extraction: local LLM is enough",
        ),
        rule(
            "extraction-s-local",
            Some("extraction"),
            Some("s"),
            None,
            None,
            "local",
            &["local"],
            "short extraction: local LLM is enough",
        ),
        rule(
            "extraction-m-acp",
            Some("extraction"),
            Some("m"),
            None,
            None,
            "acp",
            acp,
            "medium extraction delegates",
        ),
        rule(
            "extraction-l-acp",
            Some("extraction"),
            Some("l"),
            None,
            None,
            "acp",
            acp,
            "long extraction delegates",
        ),
        rule(
            "extraction-xl-acp",
            Some("extraction"),
            Some("xl"),
            None,
            None,
            "acp",
            acp,
            "XL extraction delegates (capability ctx checked)",
        ),
        rule(
            "extraction-unknown-acp",
            Some("extraction"),
            Some("unknown"),
            None,
            None,
            "acp",
            acp,
            "unknown-size extraction delegates",
        ),
        // Script: zh / high quality always ACP; en standard ACP,
        // draft local.
        rule(
            "script-zh-acp",
            Some("script"),
            None,
            Some("zh"),
            None,
            "acp",
            acp,
            "zh script quality bottleneck",
        ),
        rule(
            "script-high-acp",
            Some("script"),
            None,
            None,
            Some("high"),
            "acp",
            acp,
            "high-quality script delegates",
        ),
        rule(
            "script-critical-acp",
            Some("script"),
            None,
            None,
            Some("critical"),
            "acp",
            acp,
            "critical script delegates",
        ),
        rule(
            "script-draft-local",
            Some("script"),
            None,
            None,
            Some("draft"),
            "local",
            &["local"],
            "draft script stays local",
        ),
        rule(
            "script-acp",
            Some("script"),
            None,
            None,
            None,
            "acp",
            acp,
            "script delegates",
        ),
    ];
    for op in ["review", "thesis", "code", "research", "planning"] {
        rules.push(rule(
            &format!("{op}-acp"),
            Some(op),
            None,
            None,
            None,
            "acp",
            acp,
            "reasoning bottleneck delegates",
        ));
    }
    rules.push(rule(
        "general-local",
        None,
        None,
        None,
        None,
        "local",
        &["local"],
        "light/general work stays local",
    ));
    RoutingPolicy {
        schema: ROUTING_POLICY_SCHEMA.into(),
        rules,
        capabilities: default_capabilities(),
        learned_min_effective_samples: d_min_samples(),
        learned_min_confidence: d_min_conf(),
        learned_half_life_days: d_half_life(),
        learned_resets: vec![],
    }
}
impl RoutingPolicy {
    /// Fill empty sections from defaults (editable partial config).
    pub fn with_defaults(mut self) -> Self {
        let d = default_routing_policy();
        if self.rules.is_empty() {
            self.rules = d.rules;
        }
        if self.capabilities.is_empty() {
            self.capabilities = d.capabilities;
        }
        if self.learned_min_effective_samples <= 0.0 {
            self.learned_min_effective_samples = d.learned_min_effective_samples;
        }
        if self.learned_half_life_days <= 0.0 {
            self.learned_half_life_days = d.learned_half_life_days;
        }
        self.schema = ROUTING_POLICY_SCHEMA.into();
        self
    }
    fn match_rule(&self, d: &TaskDimensions) -> Option<&RoutingRule> {
        self.rules.iter().filter(|r| r.matches(d)).max_by_key(|r| {
            // user > default, then priority, then specificity
            (r.source == "user", r.priority, r.specificity())
        })
    }
}

// ----- RSI learned overrides (decayed evidence) -----
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LearnedOverride {
    pub bucket_key: String,
    pub provider_id: String,
    pub samples: u64,
    pub successes: u64,
    pub failures: u64,
    /// Sum of decay weights (half-life from policy).
    pub effective_samples: f64,
    pub alpha: f64,
    pub beta: f64,
    pub beta_mean: f64,
    /// 0..1: evidence volume x separation from 0.5.
    pub confidence: f64,
    pub last_seen_unix: Option<i64>,
    pub source: String, // rsi
}
/// Decayed per-(bucket, provider) evidence. Age from
/// observed_at_unix; unknown age weighs 1 (labelled by
/// last_seen None) rather than being discarded or invented.
pub fn learned_overrides(
    metrics: &[TaskMetric],
    now_unix: i64,
    half_life_days: f64,
) -> Vec<LearnedOverride> {
    let hl = if half_life_days > 0.0 {
        half_life_days
    } else {
        30.0
    };
    let mut groups: BTreeMap<(String, String), Vec<&TaskMetric>> = BTreeMap::new();
    for m in metrics {
        let provider = m
            .provider_id
            .clone()
            .unwrap_or_else(|| m.provider_kind.clone());
        groups
            .entry((m.effective_bucket_key(), provider))
            .or_default()
            .push(m);
    }
    let mut out: Vec<LearnedOverride> = groups
        .into_iter()
        .map(|((bucket_key, provider_id), ms)| {
            let (mut alpha, mut beta, mut eff) = (1.0, 1.0, 0.0);
            let (mut ok, mut fail, mut last) = (0u64, 0u64, None::<i64>);
            for m in &ms {
                let w = match m.observed_at_unix {
                    Some(t) => {
                        last = Some(last.map_or(t, |l: i64| l.max(t)));
                        let age_days = ((now_unix - t).max(0) as f64) / 86_400.0;
                        0.5f64.powf(age_days / hl)
                    }
                    None => 1.0,
                };
                eff += w;
                alpha += w * m.reward();
                beta += w * (1.0 - m.reward());
                if m.succeeded() {
                    ok += 1;
                } else {
                    fail += 1;
                }
            }
            let beta_mean = alpha / (alpha + beta);
            let confidence = (eff / (eff + 5.0)) * ((beta_mean - 0.5).abs() * 2.0);
            LearnedOverride {
                bucket_key,
                provider_id,
                samples: ms.len() as u64,
                successes: ok,
                failures: fail,
                effective_samples: eff,
                alpha,
                beta,
                beta_mean,
                confidence,
                last_seen_unix: last,
                source: "rsi".into(),
            }
        })
        .collect();
    out.sort_by(|a, b| {
        a.bucket_key.cmp(&b.bucket_key).then(
            b.beta_mean
                .partial_cmp(&a.beta_mean)
                .unwrap_or(std::cmp::Ordering::Equal),
        )
    });
    out
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RouteDecision {
    pub bucket_key: String,
    pub dimensions: TaskDimensions,
    /// acp | local
    pub target: String,
    pub provider_id: Option<String>,
    pub matched_rule: Option<String>,
    pub rule_source: Option<String>,
    /// policy | learned_override | local_only | fallback
    pub decided_by: String,
    pub reason: String,
    pub evidence: String,
    pub eligible_providers: Vec<String>,
    pub excluded: BTreeMap<String, String>,
    pub learned: Vec<LearnedOverride>,
}
/// Full routing: local-only hard rule > user rule > learned
/// override (thresholded, capability+availability filtered) >
/// default policy rule > local fallback. `available` = provider
/// ids actually usable now (CLI present, not quota-cooled);
/// empty available_acp means ACP target falls back to local.
pub fn resolve_route(
    dims: &TaskDimensions,
    policy: &RoutingPolicy,
    available_acp: &[String],
    metrics: &[TaskMetric],
    now_unix: i64,
) -> RouteDecision {
    let d = dims.clone().normalized();
    let bucket = d.bucket_key();
    let live: Vec<TaskMetric> = metrics
        .iter()
        .filter(|m| {
            !policy.learned_resets.iter().any(|r| {
                r.bucket_key == m.effective_bucket_key()
                    && r.provider_id.as_deref().map_or(true, |p| {
                        Some(p) == m.provider_id.as_deref() || p == m.provider_kind
                    })
                    && m.observed_at_unix.map_or(true, |t| t <= r.reset_at_unix)
            })
        })
        .cloned()
        .collect();
    let learned: Vec<LearnedOverride> =
        learned_overrides(&live, now_unix, policy.learned_half_life_days)
            .into_iter()
            .filter(|o| o.bucket_key == bucket)
            .collect();
    let mut excluded = BTreeMap::new();
    let eligible = |ids: &[String], excluded: &mut BTreeMap<String, String>| -> Vec<String> {
        ids.iter()
            .filter(|id| {
                match policy.capabilities.iter().find(|c| &c.provider_id == *id) {
                    Some(c) => match c.eligibility(&d) {
                        Ok(()) => true,
                        Err(why) => {
                            excluded.insert((*id).clone(), why);
                            false
                        }
                    },
                    None => true, // unregistered provider: no declared limits
                }
            })
            .cloned()
            .collect()
    };
    let base = |target: &str,
                provider: Option<String>,
                rule: Option<&RoutingRule>,
                by: &str,
                reason: String,
                evidence: String,
                eligible_providers: Vec<String>,
                excluded: BTreeMap<String, String>| RouteDecision {
        bucket_key: bucket.clone(),
        dimensions: d.clone(),
        target: target.into(),
        provider_id: provider,
        matched_rule: rule.map(|r| r.id.clone()),
        rule_source: rule.map(|r| r.source.clone()),
        decided_by: by.into(),
        reason,
        evidence,
        eligible_providers,
        excluded,
        learned: learned.clone(),
    };
    if d.is_local_only() {
        return base(
            "local",
            Some("media_local".into()),
            policy.match_rule(&d),
            "local_only",
            format!("modality {} stays on local models", d.modality),
            "hard rule: local-only modality".into(),
            vec!["media_local".into()],
            excluded,
        );
    }
    let rule = policy.match_rule(&d);
    let rule_target = rule
        .map(|r| r.target.clone())
        .unwrap_or_else(|| "local".into());
    let preferred: Vec<String> = rule
        .map(|r| r.preferred_providers.clone())
        .unwrap_or_else(|| vec!["local".into()]);
    // Learned override: best decayed provider for this exact
    // bucket, only past evidence thresholds, never vs user rule.
    if rule.map(|r| r.source.as_str()) != Some("user") {
        if let Some(best) = learned
            .iter()
            .filter(|o| {
                o.effective_samples >= policy.learned_min_effective_samples
                    && o.confidence >= policy.learned_min_confidence
            })
            .max_by(|a, b| {
                a.beta_mean
                    .partial_cmp(&b.beta_mean)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
        {
            let is_acp = available_acp.contains(&best.provider_id)
                || ACP_DELEGATE_PREFERENCE.contains(&best.provider_id.as_str());
            let pool: Vec<String> = if is_acp {
                available_acp
                    .iter()
                    .filter(|p| *p == &best.provider_id)
                    .cloned()
                    .collect()
            } else {
                vec![best.provider_id.clone()]
            };
            let elig = eligible(&pool, &mut excluded);
            if let Some(provider) = elig.first() {
                let target = if is_acp { "acp" } else { "local" };
                // Only report as override when it changes the
                // policy outcome; agreement is policy evidence.
                if target != rule_target || preferred.first().map(|p| p != provider).unwrap_or(true)
                {
                    return base(
                        target,
                        Some(provider.clone()),
                        rule,
                        "learned_override",
                        format!("RSI evidence for bucket prefers {provider}"),
                        format!(
                            "samples={} eff={:.1} ok={} fail={} beta_mean={:.3} confidence={:.3}",
                            best.samples,
                            best.effective_samples,
                            best.successes,
                            best.failures,
                            best.beta_mean,
                            best.confidence
                        ),
                        elig,
                        excluded,
                    );
                }
            }
        }
    }
    if rule_target == "acp" {
        // Preferred order first, then any other available ACP.
        let mut ordered: Vec<String> = preferred
            .iter()
            .filter(|p| available_acp.contains(p))
            .cloned()
            .collect();
        for p in available_acp {
            if !ordered.contains(p) {
                ordered.push(p.clone());
            }
        }
        let elig = eligible(&ordered, &mut excluded);
        if let Some(provider) = elig.first() {
            return base(
                "acp",
                Some(provider.clone()),
                rule,
                "policy",
                format!(
                    "rule {} delegates {} to ACP {provider}",
                    rule.map(|r| r.id.as_str()).unwrap_or("-"),
                    d.operation
                ),
                format!("bucket={bucket}"),
                elig,
                excluded,
            );
        }
        return base(
            "local",
            Some("local".into()),
            rule,
            "fallback",
            "no eligible ACP provider available; local fallback".into(),
            format!("available={available_acp:?} excluded={excluded:?}"),
            vec!["local".into()],
            excluded,
        );
    }
    let elig = eligible(&preferred, &mut excluded);
    base(
        "local",
        Some(elig.first().cloned().unwrap_or_else(|| "local".into())),
        rule,
        "policy",
        format!(
            "rule {} keeps {} local",
            rule.map(|r| r.id.as_str()).unwrap_or("-"),
            d.operation
        ),
        format!("bucket={bucket}"),
        elig,
        excluded,
    )
}

/// Parse a bucket_key back into dimensions (assignment table
/// rows for observed buckets; estimates stay unknown).
pub fn parse_bucket_key(key: &str) -> Option<TaskDimensions> {
    let mut parts = key.split('|');
    let head = parts.next()?;
    let (modality, operation) = head.split_once('/')?;
    let mut d = TaskDimensions {
        modality: modality.into(),
        operation: operation.into(),
        ..Default::default()
    };
    for part in parts {
        let (k, v) = part.split_once(':')?;
        match k {
            "in" => d.input_bucket = v.into(),
            "ctx" => d.context_bucket = v.into(),
            "out" => d.output_bucket = v.into(),
            "lang" => d.language = v.into(),
            "dom" => d.domain = v.into(),
            "lat" => d.latency_tier = v.into(),
            "q" => d.quality_tier = v.into(),
            _ => return None,
        }
    }
    Some(d.normalized())
}
/// Seed assignment-table rows: the taxonomy examples an owner
/// manages before any evidence exists.
pub fn assignment_seed_dimensions() -> Vec<TaskDimensions> {
    let mk = |op: &str, input: u64, out: u64, lang: &str, q: &str| {
        let mut d = classify_dimensions("", Some(op), Some(input), Some(out));
        d.language = lang.into();
        d.quality_tier = q.into();
        d.normalized()
    };
    vec![
        mk("extraction", 500, 300, "en", "standard"),
        mk("extraction", 8_000, 800, "en", "standard"),
        mk("extraction", 30_000, 800, "en", "high"),
        mk("extraction", 30_000, 800, "zh", "high"),
        mk("script", 6_000, 2_000, "en", "standard"),
        mk("script", 6_000, 2_000, "zh", "high"),
        mk("script", 6_000, 2_000, "en", "draft"),
        mk("review", 8_000, 1_000, "en", "high"),
        mk("thesis", 8_000, 1_500, "en", "high"),
        mk("code", 8_000, 2_000, "en", "standard"),
        mk("research", 16_000, 2_000, "en", "standard"),
        mk("planning", 4_000, 1_500, "en", "standard"),
        mk("tts", 1_000, 0, "zh", "high"),
        mk("asr", 0, 2_000, "en", "standard"),
        mk("image", 200, 0, "en", "standard"),
        mk("video", 500, 0, "en", "standard"),
        mk("embedding", 1_000, 0, "en", "standard"),
        mk("general", 1_000, 500, "en", "standard"),
    ]
}

// ----- task-type-centric metrics: universal + task-specific -----
//
// One schema, two layers. Universal: latency p50/p95,
// throughput (tok/s, chars/s, audio-sec/s), cost/quota,
// success/retry, quality, resource load, model switches,
// context fit, user rating. Task-specific quality fields are
// named per operation (extraction quote precision/recall
// proxy, script coherence/citation, TTS pace/F0/timbre/CER,
// ASR WER/CER, image readability, video QA, publish success)
// and composite into task_specific_quality. Providers in a
// bucket are compared by composite utility AND Pareto
// frontier — utility alone hides trade-offs, so both ship,
// plus a priority fallback order for routing.

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TaskSpecificMetrics {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote_precision: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote_recall_proxy: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coherence: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub citation_coverage: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pace_syllables_per_min: Option<f64>,
    /// |actual-target|/target, 0 = on pace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pace_deviation: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub f0_cv: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timbre_similarity: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cer: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wer: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readability: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_qa: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publish_success: Option<f64>,
    /// 1..=5 owner rating.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_rating: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_seconds: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chars: Option<u64>,
    /// 0..1 how well input fit provider context (1 = comfortable).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_fit: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_switches: Option<u64>,
    /// 0..1 host resource load during the leaf.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_load: Option<f64>,
    /// Future task-specific fields without a schema break.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, f64>,
}
impl TaskSpecificMetrics {
    fn clamped(mut self) -> Self {
        for v in [
            &mut self.quote_precision,
            &mut self.quote_recall_proxy,
            &mut self.coherence,
            &mut self.citation_coverage,
            &mut self.timbre_similarity,
            &mut self.readability,
            &mut self.video_qa,
            &mut self.publish_success,
            &mut self.context_fit,
            &mut self.resource_load,
        ] {
            if let Some(x) = v {
                *x = x.clamp(0.0, 1.0);
            }
        }
        if let Some(r) = self.user_rating {
            self.user_rating = Some(r.clamp(1.0, 5.0));
        }
        self
    }
    /// Named means for UI tables (only reported fields).
    pub fn named(&self) -> BTreeMap<String, f64> {
        let mut m = self.extra.clone();
        macro_rules! put {
            ($n:expr, $v:expr) => {
                if let Some(x) = $v {
                    m.insert($n.into(), x);
                }
            };
        }
        put!("quote_precision", self.quote_precision);
        put!("quote_recall_proxy", self.quote_recall_proxy);
        put!("coherence", self.coherence);
        put!("citation_coverage", self.citation_coverage);
        put!("pace_syllables_per_min", self.pace_syllables_per_min);
        put!("pace_deviation", self.pace_deviation);
        put!("f0_cv", self.f0_cv);
        put!("timbre_similarity", self.timbre_similarity);
        put!("cer", self.cer);
        put!("wer", self.wer);
        put!("readability", self.readability);
        put!("video_qa", self.video_qa);
        put!("publish_success", self.publish_success);
        put!("user_rating", self.user_rating);
        put!("audio_seconds", self.audio_seconds);
        put!("context_fit", self.context_fit);
        put!("resource_load", self.resource_load);
        m
    }
}
/// Composite task-specific quality 0..1 for an operation;
/// error-rate fields invert. None when nothing reported.
pub fn task_specific_quality(operation: &str, t: &TaskSpecificMetrics) -> Option<f64> {
    let inv = |x: Option<f64>| x.map(|v| (1.0 - v).clamp(0.0, 1.0));
    let parts: Vec<Option<f64>> = match operation {
        "extraction" => vec![t.quote_precision, t.quote_recall_proxy],
        "script" => vec![t.coherence, t.citation_coverage],
        "tts" => vec![
            inv(t.pace_deviation),
            inv(t.f0_cv),
            t.timbre_similarity,
            inv(t.cer),
        ],
        "asr" => vec![inv(t.wer), inv(t.cer)],
        "image" => vec![t.readability],
        "video" | "media" => vec![t.video_qa],
        "publish" | "handler" => vec![t.publish_success],
        _ => vec![t.coherence, t.readability, t.video_qa],
    };
    let vals: Vec<f64> = parts.into_iter().flatten().collect();
    if vals.is_empty() {
        None
    } else {
        Some(vals.iter().sum::<f64>() / vals.len() as f64)
    }
}
pub fn percentile(sorted: &[f64], q: f64) -> Option<f64> {
    if sorted.is_empty() {
        return None;
    }
    let idx = ((sorted.len() - 1) as f64 * q).round() as usize;
    Some(sorted[idx.min(sorted.len() - 1)])
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BucketProviderStats {
    pub bucket_key: String,
    pub operation: String,
    pub provider_id: String,
    pub model: Option<String>,
    pub samples: u64,
    pub effective_samples: f64,
    pub success_rate: f64,
    pub retry_rate: f64,
    pub latency_p50_ms: Option<f64>,
    pub latency_p95_ms: Option<f64>,
    pub throughput_tok_s: Option<f64>,
    pub throughput_chars_s: Option<f64>,
    /// Audio seconds produced/consumed per wall second.
    pub throughput_audio_s: Option<f64>,
    pub mean_cost: Option<f64>,
    pub total_cost: Option<f64>,
    pub quota_used: f64,
    pub quality_mean: Option<f64>,
    pub task_specific_quality: Option<f64>,
    pub task_specific: BTreeMap<String, f64>,
    pub user_rating_mean: Option<f64>,
    pub context_fit_mean: Option<f64>,
    pub model_switches_mean: Option<f64>,
    pub resource_load_mean: Option<f64>,
    /// Composite: quality/success/rating minus relative
    /// latency+cost penalties (within-bucket normalized).
    pub utility: f64,
    pub confidence: f64,
    pub pareto_optimal: bool,
    /// 1-based fallback order within the bucket.
    pub priority_rank: usize,
}
/// Per-(bucket, provider, model) stats with decayed confidence,
/// utility, Pareto flag and priority fallback order.
pub fn task_type_stats(
    metrics: &[TaskMetric],
    now_unix: i64,
    half_life_days: f64,
) -> Vec<BucketProviderStats> {
    let hl = if half_life_days > 0.0 {
        half_life_days
    } else {
        30.0
    };
    let mut groups: BTreeMap<(String, String, Option<String>), Vec<&TaskMetric>> = BTreeMap::new();
    for m in metrics {
        let provider = m
            .provider_id
            .clone()
            .unwrap_or_else(|| m.provider_kind.clone());
        groups
            .entry((m.effective_bucket_key(), provider, m.model.clone()))
            .or_default()
            .push(m);
    }
    let mean = |vals: &[f64]| {
        if vals.is_empty() {
            None
        } else {
            Some(vals.iter().sum::<f64>() / vals.len() as f64)
        }
    };
    let mut out: Vec<BucketProviderStats> = groups
        .into_iter()
        .map(|((bucket_key, provider_id, model), ms)| {
            let operation = ms[0]
                .dimensions
                .as_ref()
                .map(|d| d.operation.clone())
                .unwrap_or_else(|| ms[0].task_kind.clone());
            let mut durations: Vec<f64> = ms
                .iter()
                .filter_map(|m| m.duration_ms.map(|d| d as f64))
                .collect();
            durations.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let (mut eff, mut weighted_reward) = (0.0, 0.0);
            for m in &ms {
                let w = match m.observed_at_unix {
                    Some(t) => 0.5f64.powf(((now_unix - t).max(0) as f64 / 86_400.0) / hl),
                    None => 1.0,
                };
                eff += w;
                weighted_reward += w * m.reward();
            }
            let beta_mean = (1.0 + weighted_reward) / (2.0 + eff);
            let confidence = (eff / (eff + 5.0)) * ((beta_mean - 0.5).abs() * 2.0);
            let tok_s: Vec<f64> = ms
                .iter()
                .filter_map(|m| match (m.output_tokens, m.duration_ms) {
                    (Some(t), Some(d)) if d > 0 => Some(t as f64 / (d as f64 / 1000.0)),
                    _ => None,
                })
                .collect();
            let chars_s: Vec<f64> = ms
                .iter()
                .filter_map(|m| {
                    match (
                        m.task_specific.as_ref().and_then(|t| t.chars),
                        m.duration_ms,
                    ) {
                        (Some(c), Some(d)) if d > 0 => Some(c as f64 / (d as f64 / 1000.0)),
                        _ => None,
                    }
                })
                .collect();
            let audio_s: Vec<f64> = ms
                .iter()
                .filter_map(|m| {
                    match (
                        m.task_specific.as_ref().and_then(|t| t.audio_seconds),
                        m.duration_ms,
                    ) {
                        (Some(a), Some(d)) if d > 0 => Some(a / (d as f64 / 1000.0)),
                        _ => None,
                    }
                })
                .collect();
            let mut named_sum: BTreeMap<String, (f64, u64)> = BTreeMap::new();
            let mut tsq: Vec<f64> = Vec::new();
            for m in &ms {
                if let Some(t) = &m.task_specific {
                    for (k, v) in t.named() {
                        let e = named_sum.entry(k).or_default();
                        e.0 += v;
                        e.1 += 1;
                    }
                    if let Some(q) = task_specific_quality(&operation, t) {
                        tsq.push(q);
                    }
                }
            }
            let costs: Vec<f64> = ms.iter().filter_map(|m| m.cost_amount).collect();
            BucketProviderStats {
                bucket_key,
                operation,
                provider_id,
                model,
                samples: ms.len() as u64,
                effective_samples: eff,
                success_rate: ms.iter().filter(|m| m.succeeded()).count() as f64 / ms.len() as f64,
                retry_rate: ms.iter().map(|m| m.retries).sum::<u64>() as f64 / ms.len() as f64,
                latency_p50_ms: percentile(&durations, 0.50),
                latency_p95_ms: percentile(&durations, 0.95),
                throughput_tok_s: mean(&tok_s),
                throughput_chars_s: mean(&chars_s),
                throughput_audio_s: mean(&audio_s),
                mean_cost: mean(&costs),
                total_cost: if costs.is_empty() {
                    None
                } else {
                    Some(costs.iter().sum())
                },
                quota_used: ms.iter().filter_map(|m| m.quota_used).sum(),
                quality_mean: mean(
                    &ms.iter()
                        .filter_map(|m| m.quality_score)
                        .collect::<Vec<_>>(),
                ),
                task_specific_quality: mean(&tsq),
                task_specific: named_sum
                    .into_iter()
                    .map(|(k, (sum, n))| (k, sum / n as f64))
                    .collect(),
                user_rating_mean: mean(
                    &ms.iter()
                        .filter_map(|m| m.task_specific.as_ref().and_then(|t| t.user_rating))
                        .collect::<Vec<_>>(),
                ),
                context_fit_mean: mean(
                    &ms.iter()
                        .filter_map(|m| m.task_specific.as_ref().and_then(|t| t.context_fit))
                        .collect::<Vec<_>>(),
                ),
                model_switches_mean: mean(
                    &ms.iter()
                        .filter_map(|m| {
                            m.task_specific
                                .as_ref()
                                .and_then(|t| t.model_switches)
                                .map(|v| v as f64)
                        })
                        .collect::<Vec<_>>(),
                ),
                resource_load_mean: mean(
                    &ms.iter()
                        .filter_map(|m| m.task_specific.as_ref().and_then(|t| t.resource_load))
                        .collect::<Vec<_>>(),
                ),
                utility: 0.0,
                confidence,
                pareto_optimal: false,
                priority_rank: 0,
            }
        })
        .collect();
    // Utility + Pareto + priority within each bucket.
    let buckets: Vec<String> = {
        let mut b: Vec<String> = out.iter().map(|s| s.bucket_key.clone()).collect();
        b.sort();
        b.dedup();
        b
    };
    for bucket in buckets {
        let idx: Vec<usize> = out
            .iter()
            .enumerate()
            .filter(|(_, s)| s.bucket_key == bucket)
            .map(|(i, _)| i)
            .collect();
        let max_p95 = idx
            .iter()
            .filter_map(|&i| out[i].latency_p95_ms)
            .fold(0.0f64, f64::max);
        let max_cost = idx
            .iter()
            .filter_map(|&i| out[i].mean_cost)
            .fold(0.0f64, f64::max);
        for &i in &idx {
            let s = &out[i];
            let quality = s
                .task_specific_quality
                .or(s.quality_mean)
                .unwrap_or(s.success_rate);
            let rating = s
                .user_rating_mean
                .map(|r| (r - 1.0) / 4.0)
                .unwrap_or(quality);
            let lat_pen = match s.latency_p95_ms {
                Some(p) if max_p95 > 0.0 => p / max_p95,
                _ => 0.5,
            };
            let cost_pen = match s.mean_cost {
                Some(c) if max_cost > 0.0 => c / max_cost,
                _ => 0.0,
            };
            out[i].utility = 0.50 * quality + 0.20 * s.success_rate + 0.15 * rating
                - 0.10 * lat_pen
                - 0.05 * cost_pen
                - 0.05 * s.retry_rate.min(1.0);
        }
        for &i in &idx {
            let a = out[i].clone();
            let dominated = idx.iter().any(|&j| {
                if j == i {
                    return false;
                }
                let b = &out[j];
                let qa = a.task_specific_quality.or(a.quality_mean).unwrap_or(0.0);
                let qb = b.task_specific_quality.or(b.quality_mean).unwrap_or(0.0);
                let la = a.latency_p95_ms.unwrap_or(f64::MAX);
                let lb = b.latency_p95_ms.unwrap_or(f64::MAX);
                let ca = a.mean_cost.unwrap_or(0.0);
                let cb = b.mean_cost.unwrap_or(0.0);
                qb >= qa
                    && b.success_rate >= a.success_rate
                    && lb <= la
                    && cb <= ca
                    && (qb > qa || b.success_rate > a.success_rate || lb < la || cb < ca)
            });
            out[i].pareto_optimal = !dominated;
        }
        let mut order = idx.clone();
        order.sort_by(|&a, &b| {
            out[b]
                .pareto_optimal
                .cmp(&out[a].pareto_optimal)
                .then(
                    out[b]
                        .utility
                        .partial_cmp(&out[a].utility)
                        .unwrap_or(std::cmp::Ordering::Equal),
                )
                .then(
                    out[b]
                        .confidence
                        .partial_cmp(&out[a].confidence)
                        .unwrap_or(std::cmp::Ordering::Equal),
                )
        });
        for (rank, i) in order.into_iter().enumerate() {
            out[i].priority_rank = rank + 1;
        }
    }
    out.sort_by(|a, b| {
        a.bucket_key
            .cmp(&b.bucket_key)
            .then(a.priority_rank.cmp(&b.priority_rank))
    });
    out
}

/// Provider stats grouped by exact bucket (finer than task_kind).
pub fn bucket_provider_stats(metrics: &[TaskMetric]) -> Vec<ProviderStats> {
    let mut groups: BTreeMap<String, Vec<TaskMetric>> = BTreeMap::new();
    for m in metrics {
        groups
            .entry(m.effective_bucket_key())
            .or_default()
            .push(m.clone());
    }
    let mut out = Vec::new();
    for (bucket, ms) in groups {
        for mut s in provider_stats(&ms) {
            s.bucket_key = Some(bucket.clone());
            out.push(s);
        }
    }
    out
}

#[cfg(test)]
mod metric_tests {
    use super::*;

    fn metric(id: &str, kind: &str, provider: &str, status: &str) -> TaskMetric {
        TaskMetric {
            id: id.into(),
            task_kind: kind.into(),
            provider_kind: if provider == "local" { "llm" } else { "acp" }.into(),
            provider_id: Some(provider.into()),
            status: status.into(),
            workflow_run_id: Some("wf1".into()),
            conversation_id: Some("conv1".into()),
            goal_id: Some("goal1".into()),
            duration_ms: Some(1000),
            input_tokens: Some(100),
            output_tokens: Some(50),
            quality_score: Some(0.9),
            qa_passed: Some(true),
            ..Default::default()
        }
        .normalized()
    }

    #[test]
    fn rollup_hierarchy_and_unknown_not_zero() {
        let mut a = metric("a", "extraction", "copilot", "completed");
        a.cost_amount = Some(0.5);
        a.cost_currency = Some("USD".into());
        a.quota_used = Some(1.0);
        let mut b = metric("b", "media", "local", "failed");
        b.duration_ms = None;
        b.input_tokens = None;
        b.output_tokens = None;
        b.quality_score = None;
        b.errors = 2;
        let h = hierarchical_rollup(&[a, b]);
        assert_eq!(h.total.leaves, 2);
        assert_eq!(h.total.duration_ms, Some(1000));
        assert_eq!(h.total.duration_reported, 1);
        assert_eq!(h.total.tokens_reported, 1);
        assert_eq!(h.by_workflow[0].leaves, 2);
        assert_eq!(h.by_conversation[0].key, "conv1");
        assert_eq!(h.by_goal[0].key, "goal1");
        assert_eq!(h.total.cost_by_currency["USD"], 0.5);
        assert_eq!(h.total.errors, 2);
    }

    #[test]
    fn beta_ucb_prefers_proven_provider() {
        let mut ms: Vec<TaskMetric> = (0..8)
            .map(|i| metric(&format!("c{i}"), "extraction", "copilot", "completed"))
            .collect();
        ms.extend((0..8).map(|i| metric(&format!("l{i}"), "extraction", "local", "failed")));
        let stats = provider_stats(&ms);
        let cop = stats.iter().find(|s| s.provider_id == "copilot").unwrap();
        let loc = stats.iter().find(|s| s.provider_id == "local").unwrap();
        assert!(cop.beta_mean > 0.8, "{}", cop.beta_mean);
        assert!(loc.beta_mean < 0.2, "{}", loc.beta_mean);
        assert!(cop.ucb > loc.ucb);
        let d = delegate_decision("extraction", &["opencode".into(), "copilot".into()], &stats);
        assert_eq!(d.target, "acp");
        assert_eq!(d.provider_id.as_deref(), Some("copilot"));
    }

    #[test]
    fn delegate_policy_media_local_bottleneck_acp_fallback() {
        let stats = vec![];
        assert_eq!(
            delegate_decision("media", &["copilot".into()], &stats).target,
            "local"
        );
        assert_eq!(
            delegate_decision("tts", &["copilot".into()], &stats).target,
            "local"
        );
        assert_eq!(
            delegate_decision("general", &["copilot".into()], &stats).target,
            "local"
        );
        let d = delegate_decision("script", &[], &stats);
        assert_eq!(d.target, "local");
        assert!(d.reason.contains("fallback"));
        // Unexplored: preference order copilot > opencode > agy.
        let d = delegate_decision(
            "review",
            &["antigravity".into(), "opencode".into(), "copilot".into()],
            &stats,
        );
        assert_eq!(d.provider_id.as_deref(), Some("copilot"));
        assert_eq!(
            classify_task_kind("extract claims from transcript"),
            "extraction"
        );
        assert_eq!(classify_task_kind("render video slideshow mp4"), "media");
    }
    #[test]
    fn taxonomy_buckets_and_examples_route() {
        let policy = default_routing_policy();
        let acp = vec!["copilot".into(), "opencode".into()];
        // Extraction short/med/long: only med/long delegate.
        for (tokens, bucket, target) in [
            (500, "xs", "local"),
            (2_000, "s", "local"),
            (8_000, "m", "acp"),
            (30_000, "l", "acp"),
            (90_000, "xl", "acp"),
        ] {
            let d = classify_dimensions(
                "extract claims from this earnings transcript",
                Some("extraction"),
                Some(tokens),
                Some(800),
            );
            assert_eq!(d.input_bucket, bucket, "{tokens}");
            assert_eq!(d.modality, "text_to_text");
            assert_eq!(d.domain, "finance");
            let r = resolve_route(&d, &policy, &acp, &[], 0);
            assert_eq!(r.target, target, "{tokens} {}", r.bucket_key);
            assert!(r.bucket_key.contains("extraction"));
        }
        // Script zh vs en draft vs en standard.
        let zh = classify_dimensions(
            "为这期播客写中文评论脚本，股票投资分析",
            Some("script"),
            Some(6_000),
            Some(2_000),
        );
        assert_eq!(zh.language, "zh");
        assert_eq!(resolve_route(&zh, &policy, &acp, &[], 0).target, "acp");
        let en_draft = classify_dimensions(
            "rough draft script about markets",
            Some("script"),
            Some(6_000),
            Some(2_000),
        );
        assert_eq!(en_draft.language, "en");
        assert_eq!(en_draft.quality_tier, "draft");
        assert_eq!(
            resolve_route(&en_draft, &policy, &acp, &[], 0).target,
            "local"
        );
        // Media modalities never delegate, even with ACP free.
        for (kind, modality) in [
            ("tts", "text_to_tts"),
            ("asr", "audio_to_text"),
            ("image", "text_to_image"),
            ("video", "text_to_video"),
            ("embedding", "text_to_embedding"),
        ] {
            let d = classify_dimensions("", Some(kind), Some(100), None);
            assert_eq!(d.modality, modality);
            let r = resolve_route(&d, &policy, &acp, &[], 0);
            assert_eq!(
                (r.target.as_str(), r.decided_by.as_str()),
                ("local", "local_only")
            );
        }
        // Capability: XL context beyond copilot cap -> excluded
        // with reason, local fallback (not silent success).
        let huge = classify_dimensions(
            "extract claims",
            Some("extraction"),
            Some(200_000),
            Some(800),
        );
        let r = resolve_route(&huge, &policy, &acp, &[], 0);
        assert_eq!(r.target, "local");
        assert!(
            r.excluded["copilot"].contains("context"),
            "{:?}",
            r.excluded
        );
        // Bucket rollup separates short vs long extraction.
        let mut a = metric("a", "extraction", "local", "completed");
        a.dimensions = Some(classify_dimensions(
            "x",
            Some("extraction"),
            Some(500),
            None,
        ));
        let mut b = metric("b", "extraction", "copilot", "completed");
        b.dimensions = Some(classify_dimensions(
            "x",
            Some("extraction"),
            Some(30_000),
            None,
        ));
        let h = hierarchical_rollup(&[a.normalized(), b.normalized()]);
        assert_eq!(h.by_bucket.len(), 2);
        assert_eq!(h.total.buckets.len(), 2);
        assert_eq!(
            bucket_provider_stats(
                &h.by_bucket
                    .iter()
                    .map(|_| metric("z", "extraction", "copilot", "completed"))
                    .collect::<Vec<_>>()
            )
            .len(),
            1
        );
    }

    #[test]
    fn learned_override_decay_and_user_rule_precedence() {
        let policy = default_routing_policy();
        let acp = vec!["copilot".into(), "opencode".into()];
        let dims = classify_dimensions(
            "extract claims earnings",
            Some("extraction"),
            Some(20_000),
            Some(800),
        );
        let now = 1_800_000_000i64;
        let mk = |i: usize, provider: &str, status: &str, age_days: i64| {
            let mut m = metric(&format!("{provider}{i}"), "extraction", provider, status);
            m.dimensions = Some(dims.clone());
            m.observed_at_unix = Some(now - age_days * 86_400);
            m.normalized()
        };
        // Fresh evidence: local beats copilot in this bucket ->
        // override flips ACP policy to local.
        let mut ms: Vec<TaskMetric> = (0..12).map(|i| mk(i, "local", "completed", 1)).collect();
        ms.extend((0..12).map(|i| mk(i, "copilot", "failed", 1)));
        let r = resolve_route(&dims, &policy, &acp, &ms, now);
        assert_eq!(
            (r.target.as_str(), r.decided_by.as_str()),
            ("local", "learned_override"),
            "{r:?}"
        );
        assert!(r.learned[0].confidence > 0.35);
        // Same evidence 180 days old: decayed below threshold,
        // policy decides again.
        let old: Vec<TaskMetric> = ms
            .iter()
            .cloned()
            .map(|mut m| {
                m.observed_at_unix = Some(now - 180 * 86_400);
                m
            })
            .collect();
        let r = resolve_route(&dims, &policy, &acp, &old, now);
        assert_eq!(
            (r.target.as_str(), r.decided_by.as_str()),
            ("acp", "policy"),
            "{r:?}"
        );
        // User rule outranks learned evidence.
        let mut user_policy = policy.clone();
        user_policy.rules.push(RoutingRule {
            id: "mine".into(),
            source: "user".into(),
            operation: Some("extraction".into()),
            target: "acp".into(),
            preferred_providers: vec!["opencode".into()],
            ..Default::default()
        });
        let r = resolve_route(&dims, &user_policy, &acp, &ms, now);
        assert_eq!(r.provider_id.as_deref(), Some("opencode"));
        assert_eq!(r.decided_by, "policy");
        // Thin evidence never overrides.
        let thin: Vec<TaskMetric> = (0..2).map(|i| mk(i, "local", "completed", 0)).collect();
        assert_eq!(
            resolve_route(&dims, &policy, &acp, &thin, now).target,
            "acp"
        );
    }
    #[test]
    fn task_type_stats_utility_pareto_priority() {
        let dims = classify_dimensions(
            "extract earnings claims",
            Some("extraction"),
            Some(20_000),
            Some(800),
        );
        let now = 1_800_000_000i64;
        let mk = |i: usize, provider: &str, dur: u64, qp: f64, cost: f64| {
            let mut m = metric(
                &format!("{provider}{i}"),
                "extraction",
                provider,
                "completed",
            );
            m.dimensions = Some(dims.clone());
            m.duration_ms = Some(dur);
            m.output_tokens = Some(800);
            m.cost_amount = Some(cost);
            m.observed_at_unix = Some(now);
            m.task_specific = Some(TaskSpecificMetrics {
                quote_precision: Some(qp),
                quote_recall_proxy: Some(qp),
                user_rating: Some(5.0),
                context_fit: Some(0.9),
                chars: Some(4000),
                ..Default::default()
            });
            m.normalized()
        };
        // copilot: high quality, slow, costly. local: lower
        // quality, fast, free. opencode: dominated on all axes.
        let mut ms: Vec<TaskMetric> = (0..10)
            .map(|i| mk(i, "copilot", 10_000 + i as u64 * 100, 0.98, 0.10))
            .collect();
        ms.extend((0..10).map(|i| mk(i, "local", 2_000, 0.80, 0.0)));
        ms.extend((0..10).map(|i| mk(i, "opencode", 12_000, 0.70, 0.20)));
        let stats = task_type_stats(&ms, now, 30.0);
        assert_eq!(stats.len(), 3);
        let get = |p: &str| stats.iter().find(|s| s.provider_id == p).unwrap();
        assert!(get("copilot").latency_p95_ms.unwrap() > 10_000.0);
        assert_eq!(get("local").latency_p50_ms, Some(2_000.0));
        assert!((get("local").throughput_tok_s.unwrap() - 400.0).abs() < 1.0);
        assert!((get("local").throughput_chars_s.unwrap() - 2000.0).abs() < 1.0);
        assert!((get("copilot").task_specific_quality.unwrap() - 0.98).abs() < 1e-9);
        assert!(get("copilot").pareto_optimal);
        assert!(get("local").pareto_optimal, "fast/free is Pareto too");
        assert!(!get("opencode").pareto_optimal, "dominated provider");
        assert_eq!(get("opencode").priority_rank, 3);
        assert!(stats[0].priority_rank == 1 && stats[0].pareto_optimal);
        // TTS composite inverts error fields.
        let tts = TaskSpecificMetrics {
            pace_deviation: Some(0.05),
            f0_cv: Some(0.07),
            timbre_similarity: Some(0.9),
            cer: Some(0.02),
            ..Default::default()
        };
        assert!(task_specific_quality("tts", &tts).unwrap() > 0.9);
        let asr = TaskSpecificMetrics {
            wer: Some(0.1),
            cer: Some(0.05),
            ..Default::default()
        };
        assert!((task_specific_quality("asr", &asr).unwrap() - 0.925).abs() < 1e-9);
    }
}
