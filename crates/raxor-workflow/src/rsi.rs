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
