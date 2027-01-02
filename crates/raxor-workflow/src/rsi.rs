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
}
