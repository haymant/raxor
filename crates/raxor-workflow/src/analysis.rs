//! Static Petri-net analyses (RSI R2, docs/RSI-VISION.md point 4).
//!
//! These analyses run over the *deterministic skeleton* of a
//! template: places, transitions, arcs, join policies, guards, and
//! registered handler effect classes. Agent/script transitions are
//! opaque contracted transitions — the analyses prove properties of
//! token flow and guard logic, never of what an agent will do.
//!
//! Analyses:
//! - reachability / co-reachability (can every node be reached from
//!   a start place, and can it reach an end place);
//! - abstract marking exploration (bounded BFS over token counts,
//!   success firings only): deadlock/stranded markings, completion
//!   reachability, unbounded places, livelock cycles that cannot
//!   reach completion;
//! - guard satisfiability / tautology (DNF over guard literals with
//!   per-path constraint solving, incl. declared param types);
//! - join correctness (quorum bounds, competing consumers, leftover
//!   tokens under any/quorum/best-effort, redundant joins);
//! - effect/dataflow (retry of non-idempotent handlers, secret_ref
//!   params flowing into output tokens, mapping overwrites,
//!   approval-requiring transitions summary).
//!
//! Severity policy (publish gate): `error` findings block publish;
//! `warning` findings publish with the report attached; `info` is
//! advisory. Structural schema errors remain the validator's job
//! (`validate_template*`); analysis tolerates structurally odd nets
//! (unknown arc endpoints are ignored here and reported there).

use crate::template::{
    lookup_handler, EffectClass, Guard, JoinPolicyV1, ParamType, RegisteredHandler,
    TemplateDefinition,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
    Info,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    pub code: String,
    pub severity: Severity,
    pub message: String,
    /// Place keys the finding is about (for diagram highlighting).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub places: Vec<String>,
    /// Transition keys the finding is about.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transitions: Vec<String>,
}

impl Finding {
    fn new(
        code: &str,
        severity: Severity,
        message: impl Into<String>,
        places: Vec<String>,
        transitions: Vec<String>,
    ) -> Self {
        Self {
            code: code.into(),
            severity,
            message: message.into(),
            places,
            transitions,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnalysisSummary {
    pub errors: usize,
    pub warnings: usize,
    pub infos: usize,
    /// True when no error-severity finding exists (publish gate).
    pub publishable: bool,
    pub places: usize,
    pub transitions: usize,
    /// Abstract markings explored (bounded; see `exploration_truncated`).
    pub markings_explored: usize,
    pub exploration_truncated: bool,
    /// A success-only firing sequence reaching a completed marking
    /// (end token, no stranded non-end tokens) exists.
    pub completion_reachable: bool,
    /// Effect-class census over transitions with a known handler.
    pub effect_classes: Vec<(String, usize)>,
    /// Transitions whose handler requires an approval gate
    /// (external non-idempotent, mutating, or workspace-write).
    pub approval_transitions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnalysisReport {
    pub findings: Vec<Finding>,
    pub summary: AnalysisSummary,
    /// What the report does and does not claim, for display.
    pub assumptions: Vec<String>,
}

/// Bounds for abstract marking exploration. Nets are capped at
/// 128 places/transitions by validation; exploration stays cheap.
const MAX_MARKINGS: usize = 20_000;
/// Token count above which a place is reported unbounded (the run
/// itself is bounded by `bounds.max_tokens`, default 1024 — a place
/// accumulating past this in the skeleton will hit that bound).
const UNBOUNDED_TOKEN_CAP: u32 = 8;

pub fn analyze_template(def: &TemplateDefinition) -> AnalysisReport {
    analyze_template_with_handlers(def, &[])
}

pub fn analyze_template_with_handlers(
    def: &TemplateDefinition,
    extra: &[RegisteredHandler],
) -> AnalysisReport {
    let mut findings = Vec::new();
    let place_keys: Vec<String> = def.places.iter().map(|p| p.key.clone()).collect();
    let place_set: HashSet<&str> = place_keys.iter().map(|s| s.as_str()).collect();
    let transition_keys: Vec<String> = def.transitions.iter().map(|t| t.key.clone()).collect();
    let transition_set: HashSet<&str> = transition_keys.iter().map(|s| s.as_str()).collect();

    // Adjacency over known endpoints only; error_place is a real edge.
    let mut forward: HashMap<String, Vec<String>> = HashMap::new();
    let mut backward: HashMap<String, Vec<String>> = HashMap::new();
    let edge = |from: &str,
                to: &str,
                forward: &mut HashMap<String, Vec<String>>,
                backward: &mut HashMap<String, Vec<String>>| {
        forward.entry(from.into()).or_default().push(to.into());
        backward.entry(to.into()).or_default().push(from.into());
    };
    for arc in &def.arcs {
        let known = |k: &str| place_set.contains(k) || transition_set.contains(k);
        if known(&arc.from) && known(&arc.to) {
            edge(&arc.from, &arc.to, &mut forward, &mut backward);
        }
    }
    for t in &def.transitions {
        if let Some(ep) = &t.error_place {
            if place_set.contains(ep.as_str()) {
                edge(&t.key, ep, &mut forward, &mut backward);
            }
        }
    }

    let reach = |seeds: Vec<String>, adj: &HashMap<String, Vec<String>>| -> HashSet<String> {
        let mut seen: HashSet<String> = seeds.iter().cloned().collect();
        let mut queue: VecDeque<String> = seeds.into();
        while let Some(cur) = queue.pop_front() {
            if let Some(nexts) = adj.get(&cur) {
                for n in nexts {
                    if seen.insert(n.clone()) {
                        queue.push_back(n.clone());
                    }
                }
            }
        }
        seen
    };

    // ---- reachability / co-reachability ----
    let starts: Vec<String> = def.start_places().iter().map(|p| p.key.clone()).collect();
    let ends: Vec<String> = def
        .places
        .iter()
        .filter(|p| p.is_end)
        .map(|p| p.key.clone())
        .collect();
    if starts.is_empty() {
        findings.push(Finding::new(
            "no_start_place",
            Severity::Error,
            "net has no start place; no token can ever enter",
            vec![],
            vec![],
        ));
    }
    if ends.is_empty() {
        findings.push(Finding::new(
            "no_end_place",
            Severity::Error,
            "net has no end place; a run can never complete",
            vec![],
            vec![],
        ));
    }
    let reachable = reach(starts.clone(), &forward);
    let co_reachable = reach(ends.clone(), &backward);
    for p in &def.places {
        if !starts.is_empty() && !reachable.contains(&p.key) {
            findings.push(Finding::new(
                "unreachable_place",
                Severity::Error,
                format!("place {} is not reachable from any start place", p.key),
                vec![p.key.clone()],
                vec![],
            ));
        } else if !ends.is_empty() && !p.is_end && !co_reachable.contains(&p.key) {
            findings.push(Finding::new(
                "no_path_to_end",
                Severity::Error,
                format!(
                    "place {} cannot reach an end place; a token landing here strands the run",
                    p.key
                ),
                vec![p.key.clone()],
                vec![],
            ));
        }
    }
    for t in &def.transitions {
        if !starts.is_empty() && !reachable.contains(&t.key) {
            findings.push(Finding::new(
                "unreachable_transition",
                Severity::Error,
                format!(
                    "transition {} is not reachable from any start place and can never fire",
                    t.key
                ),
                vec![],
                vec![t.key.clone()],
            ));
        } else if !ends.is_empty() && !co_reachable.contains(&t.key) {
            findings.push(Finding::new(
                "no_path_to_end",
                Severity::Error,
                format!(
                    "transition {} cannot reach an end place; firing it cannot complete the run",
                    t.key
                ),
                vec![],
                vec![t.key.clone()],
            ));
        }
    }

    // ---- guards ----
    for t in &def.transitions {
        match guard_satisfiability(def, &t.guard) {
            GuardVerdict::Unsatisfiable => findings.push(Finding::new(
                "guard_unsatisfiable",
                Severity::Error,
                format!(
                    "guard on transition {} can never be true; the transition will always be skipped and its input tokens consumed",
                    t.key
                ),
                vec![],
                vec![t.key.clone()],
            )),
            GuardVerdict::Tautology => {
                if !matches!(t.guard, Guard::Always) {
                    findings.push(Finding::new(
                        "guard_always_true",
                        Severity::Info,
                        format!(
                            "guard on transition {} is always true and can be removed",
                            t.key
                        ),
                        vec![],
                        vec![t.key.clone()],
                    ));
                }
            }
            GuardVerdict::Satisfiable => {}
            GuardVerdict::Unknown => findings.push(Finding::new(
                "guard_undecided",
                Severity::Info,
                format!(
                    "guard on transition {} is too large for static satisfiability checking",
                    t.key
                ),
                vec![],
                vec![t.key.clone()],
            )),
        }
    }

    // ---- joins ----
    // Competing consumers: a consuming place feeding >1 transition.
    let mut consumers: HashMap<String, Vec<String>> = HashMap::new();
    let mut producers: HashMap<String, Vec<String>> = HashMap::new();
    for t in &def.transitions {
        for p in def.inputs_of(&t.key) {
            consumers.entry(p).or_default().push(t.key.clone());
        }
        for p in def.outputs_of(&t.key) {
            producers.entry(p).or_default().push(t.key.clone());
        }
    }
    for (place, ts) in &consumers {
        if ts.len() > 1 {
            findings.push(Finding::new(
                "competing_consumers",
                Severity::Warning,
                format!(
                    "place {place} feeds {} transitions ({}); whichever fires first takes the token, the others may starve",
                    ts.len(),
                    ts.join(", ")
                ),
                vec![place.clone()],
                ts.clone(),
            ));
        }
    }
    for t in &def.transitions {
        let inputs = def.inputs_of(&t.key);
        match &t.join {
            JoinPolicyV1::Quorum { min_count, .. } => {
                if *min_count as usize > inputs.len() {
                    findings.push(Finding::new(
                        "join_quorum_impossible",
                        Severity::Error,
                        format!(
                            "transition {} quorum requires {min_count} inputs but only {} input place(s) exist",
                            t.key,
                            inputs.len()
                        ),
                        inputs.clone(),
                        vec![t.key.clone()],
                    ));
                } else if *min_count as usize == inputs.len() && inputs.len() > 1 {
                    findings.push(Finding::new(
                        "join_quorum_is_all",
                        Severity::Info,
                        format!(
                            "transition {} quorum {min_count} of {} inputs is equivalent to an all-join",
                            t.key,
                            inputs.len()
                        ),
                        inputs.clone(),
                        vec![t.key.clone()],
                    ));
                }
            }
            JoinPolicyV1::Any {
                cancel_remaining, ..
            }
            | JoinPolicyV1::BestEffort {
                cancel_remaining, ..
            } => {
                if inputs.len() <= 1 {
                    findings.push(Finding::new(
                        "join_redundant",
                        Severity::Info,
                        format!(
                            "transition {} has a single input; its join policy has no effect",
                            t.key
                        ),
                        inputs.clone(),
                        vec![t.key.clone()],
                    ));
                } else if !cancel_remaining {
                    findings.push(Finding::new(
                        "join_leftover_tokens",
                        Severity::Warning,
                        format!(
                            "transition {} can fire before all inputs arrive and does not cancel the rest; late tokens may strand or re-fire downstream joins",
                            t.key
                        ),
                        inputs.clone(),
                        vec![t.key.clone()],
                    ));
                }
            }
            JoinPolicyV1::All { .. } => {}
        }
        if let JoinPolicyV1::Quorum {
            cancel_remaining: false,
            min_count,
            ..
        } = &t.join
        {
            if inputs.len() > *min_count as usize {
                findings.push(Finding::new(
                    "join_leftover_tokens",
                    Severity::Warning,
                    format!(
                        "transition {} quorum fires at {min_count} of {} inputs without cancelling the rest; late tokens may strand",
                        t.key,
                        inputs.len()
                    ),
                    inputs.clone(),
                    vec![t.key.clone()],
                ));
            }
        }
        // All-join input with several producers: token pairing is
        // by arrival, not by branch identity.
        if matches!(t.join, JoinPolicyV1::All { .. }) {
            for p in &inputs {
                if let Some(ps) = producers.get(p) {
                    if ps.len() > 1 {
                        findings.push(Finding::new(
                            "join_multiple_producers",
                            Severity::Info,
                            format!(
                                "input place {p} of all-join transition {} is produced by {} transitions ({}); tokens pair by arrival order",
                                t.key,
                                ps.len(),
                                ps.join(", ")
                            ),
                            vec![p.clone()],
                            vec![t.key.clone()],
                        ));
                    }
                }
            }
        }
        // Read arc on a place nothing produces and that is not a
        // start place: the read token can never exist.
        for p in def.read_inputs_of(&t.key) {
            let produced = producers.contains_key(&p)
                || def
                    .transitions
                    .iter()
                    .any(|x| x.error_place.as_deref() == Some(p.as_str()));
            let is_start = def.place(&p).map(|pl| pl.is_start).unwrap_or(false);
            if !produced && !is_start {
                findings.push(Finding::new(
                    "read_place_never_produced",
                    Severity::Warning,
                    format!(
                        "transition {} reads place {p}, but no transition produces a token there",
                        t.key
                    ),
                    vec![p],
                    vec![t.key.clone()],
                ));
            }
        }
    }

    // ---- effect / dataflow ----
    let mut effect_counts: HashMap<&'static str, usize> = HashMap::new();
    let mut approval_transitions: Vec<String> = Vec::new();
    let secret_params: HashSet<&str> = def
        .params
        .iter()
        .filter(|p| p.param_type == ParamType::SecretRef)
        .map(|p| p.name.as_str())
        .collect();
    for t in &def.transitions {
        let builtin = lookup_handler(&t.handler_key, t.handler_schema_version);
        let script = extra.iter().find(|h| {
            h.spec.handler_key == t.handler_key && h.spec.schema_version == t.handler_schema_version
        });
        let effect = builtin
            .as_ref()
            .map(|h| h.effect_class)
            .or_else(|| script.map(|h| h.spec.effect_class));
        match effect {
            Some(class) => {
                *effect_counts.entry(effect_name(class)).or_default() += 1;
                let needs_approval = class == EffectClass::ExternalNonIdempotent
                    || script.map(|h| h.requires_approval()).unwrap_or(false);
                if needs_approval {
                    approval_transitions.push(t.key.clone());
                }
                if class == EffectClass::ExternalNonIdempotent && t.retry.max_attempts > 1 {
                    let retryable = builtin
                        .as_ref()
                        .map(|h| !h.retryable_error_classes.is_empty())
                        .unwrap_or(false);
                    if !retryable {
                        findings.push(Finding::new(
                            "retry_non_idempotent",
                            Severity::Warning,
                            format!(
                                "transition {} retries a non-idempotent handler {} up to {} attempts with no proven-safe retryable error class; unknown effects must reconcile, not replay",
                                t.key, t.handler_key, t.retry.max_attempts
                            ),
                            vec![],
                            vec![t.key.clone()],
                        ));
                    }
                }
                if class == EffectClass::ExternalNonIdempotent && t.error_place.is_none() {
                    findings.push(Finding::new(
                        "external_without_error_place",
                        Severity::Info,
                        format!(
                            "transition {} ({}) has external effects and no error place; a failure routes failed tokens to its outputs and fails the run",
                            t.key, t.handler_key
                        ),
                        vec![],
                        vec![t.key.clone()],
                    ));
                }
            }
            None => findings.push(Finding::new(
                "unknown_handler",
                Severity::Warning,
                format!(
                    "transition {} handler {} v{} is not in the registry known to the analyzer; its effects are unclassified",
                    t.key, t.handler_key, t.handler_schema_version
                ),
                vec![],
                vec![t.key.clone()],
            )),
        }
        // Secret dataflow: a secret_ref param must never be copied
        // into an output token (tokens persist and export).
        for m in &t.output_mappings {
            if let Some(from) = &m.from {
                if let Some(name) = from.strip_prefix("/params/") {
                    let name = name.split('/').next().unwrap_or("");
                    if secret_params.contains(name) {
                        findings.push(Finding::new(
                            "secret_flow_to_token",
                            Severity::Error,
                            format!(
                                "transition {} copies secret_ref param {name} into its output token; tokens persist and are exported",
                                t.key
                            ),
                            def.outputs_of(&t.key),
                            vec![t.key.clone()],
                        ));
                    }
                }
            }
        }
        // Mapping overwrites.
        let mut seen_to: HashSet<&str> = HashSet::new();
        for m in &t.output_mappings {
            if !seen_to.insert(m.to.as_str()) {
                findings.push(Finding::new(
                    "mapping_overwrite",
                    Severity::Warning,
                    format!(
                        "transition {} maps output {} more than once; the later mapping wins",
                        t.key,
                        if m.to.is_empty() {
                            "(whole output)"
                        } else {
                            &m.to
                        }
                    ),
                    vec![],
                    vec![t.key.clone()],
                ));
            }
        }
        if t.output_mappings.iter().any(|m| m.to.is_empty()) && t.output_mappings.len() > 1 {
            findings.push(Finding::new(
                "mapping_whole_output",
                Severity::Warning,
                format!(
                    "transition {} replaces the whole output and also maps fields; order decides the result",
                    t.key
                ),
                vec![],
                vec![t.key.clone()],
            ));
        }
    }

    // ---- abstract marking exploration (success firings) ----
    let exploration = explore_markings(def);
    if !starts.is_empty() && !ends.is_empty() && !exploration.completion_reachable {
        findings.push(Finding::new(
            "no_completion_path",
            Severity::Error,
            "no success firing sequence completes the net (end token with no stranded tokens), even assuming every guard passes and every handler succeeds",
            ends.clone(),
            vec![],
        ));
    }
    for (places, transitions) in &exploration.deadlocks {
        findings.push(Finding::new(
            "deadlock",
            Severity::Error,
            format!(
                "reachable marking strands token(s) in {} with no enabled transition, even when every handler succeeds",
                places.join(", ")
            ),
            places.clone(),
            transitions.clone(),
        ));
    }
    for place in &exploration.unbounded_places {
        findings.push(Finding::new(
            "unbounded_place",
            Severity::Warning,
            format!(
                "place {place} accumulates tokens without bound in the skeleton (>{UNBOUNDED_TOKEN_CAP}); the run token bound will eventually fail it",
            ),
            vec![place.clone()],
            vec![],
        ));
    }
    for transitions in &exploration.livelock_cycles {
        findings.push(Finding::new(
            "potential_livelock",
            Severity::Warning,
            format!(
                "transitions {} can fire in a cycle from which completion is unreachable",
                transitions.join(", ")
            ),
            vec![],
            transitions.clone(),
        ));
    }
    if exploration.truncated {
        findings.push(Finding::new(
            "exploration_truncated",
            Severity::Info,
            format!(
                "marking exploration stopped at {MAX_MARKINGS} markings; deadlock/livelock results are partial"
            ),
            vec![],
            vec![],
        ));
    }

    // Deterministic finding order: severity, then code, then nodes.
    findings.sort_by(|a, b| {
        let rank = |s: Severity| match s {
            Severity::Error => 0,
            Severity::Warning => 1,
            Severity::Info => 2,
        };
        rank(a.severity)
            .cmp(&rank(b.severity))
            .then_with(|| a.code.cmp(&b.code))
            .then_with(|| a.places.cmp(&b.places))
            .then_with(|| a.transitions.cmp(&b.transitions))
    });
    findings.dedup();

    let errors = findings
        .iter()
        .filter(|f| f.severity == Severity::Error)
        .count();
    let warnings = findings
        .iter()
        .filter(|f| f.severity == Severity::Warning)
        .count();
    let infos = findings
        .iter()
        .filter(|f| f.severity == Severity::Info)
        .count();
    let mut effect_classes: Vec<(String, usize)> = effect_counts
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    effect_classes.sort();

    AnalysisReport {
        findings,
        summary: AnalysisSummary {
            errors,
            warnings,
            infos,
            publishable: errors == 0,
            places: def.places.len(),
            transitions: def.transitions.len(),
            markings_explored: exploration.markings,
            exploration_truncated: exploration.truncated,
            completion_reachable: exploration.completion_reachable,
            effect_classes,
            approval_transitions,
        },
        assumptions: vec![
            "Analyses cover the deterministic skeleton (token flow, joins, guards, handler effect classes); agent/script transitions are opaque — their outputs and failures are not proven.".into(),
            "Marking exploration assumes guards pass and handlers succeed; guard-skip and failure routings are checked only for reachability.".into(),
            "Error findings block publish; warnings publish with this report; info is advisory.".into(),
        ],
    }
}

fn effect_name(class: EffectClass) -> &'static str {
    match class {
        EffectClass::Pure => "pure",
        EffectClass::LocalIdempotent => "local_idempotent",
        EffectClass::ExternalNonIdempotent => "external_non_idempotent",
    }
}

// ---------- abstract marking exploration ----------

struct Exploration {
    markings: usize,
    truncated: bool,
    completion_reachable: bool,
    /// (stranded places, transitions waiting on them)
    deadlocks: Vec<(Vec<String>, Vec<String>)>,
    unbounded_places: Vec<String>,
    livelock_cycles: Vec<Vec<String>>,
}

/// Success-only token game: initial marking = one token per start
/// place. A transition is enabled when its join threshold is met by
/// distinct input places holding tokens (all: every input; any /
/// best-effort: ≥1; quorum: ≥min_count). Firing consumes one token
/// from each consumed input (all: all; any: one chosen
/// nondeterministically; quorum: min_count chosen; best-effort: all
/// present) and produces one token per output place.
fn explore_markings(def: &TemplateDefinition) -> Exploration {
    let place_index: HashMap<&str, usize> = def
        .places
        .iter()
        .enumerate()
        .map(|(i, p)| (p.key.as_str(), i))
        .collect();
    let n = def.places.len();
    let mut initial = vec![0u32; n];
    for p in def.start_places() {
        if let Some(&i) = place_index.get(p.key.as_str()) {
            initial[i] += 1;
        }
    }
    type Marking = Vec<u32>;
    let mut ids: HashMap<Marking, usize> = HashMap::new();
    let mut markings: Vec<Marking> = Vec::new();
    let mut edges: Vec<Vec<(usize, String)>> = Vec::new(); // (to, transition)
    let mut queue: VecDeque<usize> = VecDeque::new();
    let mut truncated = false;
    let mut unbounded: HashSet<String> = HashSet::new();

    let intern = |m: Marking,
                  ids: &mut HashMap<Marking, usize>,
                  markings: &mut Vec<Marking>,
                  edges: &mut Vec<Vec<(usize, String)>>,
                  queue: &mut VecDeque<usize>|
     -> Option<usize> {
        if let Some(&id) = ids.get(&m) {
            return Some(id);
        }
        if markings.len() >= MAX_MARKINGS {
            return None;
        }
        let id = markings.len();
        ids.insert(m.clone(), id);
        markings.push(m);
        edges.push(Vec::new());
        queue.push_back(id);
        Some(id)
    };
    intern(initial, &mut ids, &mut markings, &mut edges, &mut queue);

    // Precompute transition input/output place indices.
    struct TInfo {
        key: String,
        inputs: Vec<usize>,
        outputs: Vec<usize>,
        join: JoinPolicyV1,
    }
    let tinfos: Vec<TInfo> = def
        .transitions
        .iter()
        .map(|t| TInfo {
            key: t.key.clone(),
            inputs: def
                .inputs_of(&t.key)
                .iter()
                .filter_map(|p| place_index.get(p.as_str()).copied())
                .collect(),
            outputs: def
                .outputs_of(&t.key)
                .iter()
                .filter_map(|p| place_index.get(p.as_str()).copied())
                .collect(),
            join: t.join.clone(),
        })
        .collect();

    while let Some(id) = queue.pop_front() {
        let marking = markings[id].clone();
        for t in &tinfos {
            if t.inputs.is_empty() || t.outputs.is_empty() {
                continue;
            }
            let present: Vec<usize> = t
                .inputs
                .iter()
                .copied()
                .filter(|&i| marking[i] > 0)
                .collect();
            // Consumption choices (subsets of present inputs).
            let choices: Vec<Vec<usize>> = match &t.join {
                JoinPolicyV1::All { .. } => {
                    if present.len() == t.inputs.len() {
                        vec![present.clone()]
                    } else {
                        vec![]
                    }
                }
                JoinPolicyV1::Any { .. } => present.iter().map(|&i| vec![i]).collect(),
                JoinPolicyV1::Quorum { min_count, .. } => {
                    subsets_of_size(&present, *min_count as usize)
                }
                JoinPolicyV1::BestEffort { .. } => {
                    if present.is_empty() {
                        vec![]
                    } else {
                        vec![present.clone()]
                    }
                }
            };
            for consume in choices {
                let mut next = marking.clone();
                for &i in &consume {
                    next[i] -= 1;
                }
                let mut over_cap = false;
                for &o in &t.outputs {
                    next[o] += 1;
                    if next[o] > UNBOUNDED_TOKEN_CAP {
                        unbounded.insert(def.places[o].key.clone());
                        over_cap = true;
                    }
                }
                if over_cap {
                    continue; // do not explore past the cap
                }
                match intern(next, &mut ids, &mut markings, &mut edges, &mut queue) {
                    Some(to) => edges[id].push((to, t.key.clone())),
                    None => truncated = true,
                }
            }
        }
    }

    let is_completed = |m: &Marking| -> bool {
        let mut end_token = false;
        for (i, p) in def.places.iter().enumerate() {
            if m[i] > 0 {
                if p.is_end {
                    end_token = true;
                } else {
                    return false;
                }
            }
        }
        end_token
    };
    let completion_reachable = markings.iter().any(&is_completed);

    // Markings from which completion is reachable (reverse BFS).
    let mut reverse: Vec<Vec<usize>> = vec![Vec::new(); markings.len()];
    for (from, outs) in edges.iter().enumerate() {
        for (to, _) in outs {
            reverse[*to].push(from);
        }
    }
    let mut can_complete: HashSet<usize> = markings
        .iter()
        .enumerate()
        .filter(|(_, m)| is_completed(m))
        .map(|(i, _)| i)
        .collect();
    let mut stack: Vec<usize> = can_complete.iter().copied().collect();
    while let Some(cur) = stack.pop() {
        for &prev in &reverse[cur] {
            if can_complete.insert(prev) {
                stack.push(prev);
            }
        }
    }

    // Deadlocks: stranded non-end tokens, nothing enabled, not
    // completed. Dedupe by stranded place set.
    let mut deadlock_sets: HashSet<Vec<String>> = HashSet::new();
    let mut deadlocks = Vec::new();
    for (id, m) in markings.iter().enumerate() {
        if is_completed(m) || !edges[id].is_empty() {
            continue;
        }
        let stranded: Vec<String> = def
            .places
            .iter()
            .enumerate()
            .filter(|(i, p)| m[*i] > 0 && !p.is_end)
            .map(|(_, p)| p.key.clone())
            .collect();
        if stranded.is_empty() {
            continue;
        }
        if deadlock_sets.insert(stranded.clone()) {
            let waiting: Vec<String> = tinfos
                .iter()
                .filter(|t| {
                    t.inputs
                        .iter()
                        .any(|&i| stranded.contains(&def.places[i].key))
                })
                .map(|t| t.key.clone())
                .collect();
            deadlocks.push((stranded, waiting));
        }
    }

    // Livelock: cycles (SCC with a self/loop edge) among markings
    // that cannot reach completion. Kosaraju on the subgraph.
    let livelock_cycles = {
        let nodes: Vec<usize> = (0..markings.len())
            .filter(|i| !can_complete.contains(i) && !edges[*i].is_empty())
            .collect();
        let node_set: HashSet<usize> = nodes.iter().copied().collect();
        // Iterative DFS finishing order.
        let mut visited: HashSet<usize> = HashSet::new();
        let mut order: Vec<usize> = Vec::new();
        for &start in &nodes {
            if visited.contains(&start) {
                continue;
            }
            let mut st: Vec<(usize, bool)> = vec![(start, false)];
            while let Some((cur, expanded)) = st.pop() {
                if expanded {
                    order.push(cur);
                    continue;
                }
                if !visited.insert(cur) {
                    continue;
                }
                st.push((cur, true));
                for (to, _) in &edges[cur] {
                    if node_set.contains(to) && !visited.contains(to) {
                        st.push((*to, false));
                    }
                }
            }
        }
        let mut assigned: HashSet<usize> = HashSet::new();
        let mut cycles: Vec<Vec<String>> = Vec::new();
        for &start in order.iter().rev() {
            if assigned.contains(&start) {
                continue;
            }
            // Reverse-graph component.
            let mut comp: Vec<usize> = Vec::new();
            let mut st = vec![start];
            assigned.insert(start);
            while let Some(cur) = st.pop() {
                comp.push(cur);
                for &prev in &reverse[cur] {
                    if node_set.contains(&prev) && assigned.insert(prev) {
                        st.push(prev);
                    }
                }
            }
            let comp_set: HashSet<usize> = comp.iter().copied().collect();
            let cyclic = comp.len() > 1
                || comp
                    .iter()
                    .any(|&c| edges[c].iter().any(|(to, _)| *to == c));
            if cyclic {
                let mut ts: Vec<String> = comp
                    .iter()
                    .flat_map(|&c| edges[c].iter())
                    .filter(|(to, _)| comp_set.contains(to))
                    .map(|(_, t)| t.clone())
                    .collect();
                ts.sort();
                ts.dedup();
                if !ts.is_empty() && !cycles.contains(&ts) {
                    cycles.push(ts);
                }
            }
        }
        cycles
    };

    let mut unbounded_places: Vec<String> = unbounded.into_iter().collect();
    unbounded_places.sort();
    Exploration {
        markings: markings.len(),
        truncated,
        completion_reachable,
        deadlocks,
        unbounded_places,
        livelock_cycles,
    }
}

fn subsets_of_size(items: &[usize], k: usize) -> Vec<Vec<usize>> {
    if k == 0 || k > items.len() {
        return vec![];
    }
    if items.len() > 16 {
        // Bounded: first-k and last-k choices only (exploration is
        // already approximate for very wide joins).
        return vec![items[..k].to_vec(), items[items.len() - k..].to_vec()];
    }
    let mut out = Vec::new();
    let mut cur: Vec<usize> = Vec::new();
    fn rec(
        items: &[usize],
        k: usize,
        start: usize,
        cur: &mut Vec<usize>,
        out: &mut Vec<Vec<usize>>,
    ) {
        if cur.len() == k {
            out.push(cur.clone());
            return;
        }
        for i in start..items.len() {
            cur.push(items[i]);
            rec(items, k, i + 1, cur, out);
            cur.pop();
        }
    }
    rec(items, k, 0, &mut cur, &mut out);
    out
}

// ---------- guard satisfiability ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GuardVerdict {
    Satisfiable,
    Unsatisfiable,
    Tautology,
    Unknown,
}

/// One guard atom (leaf) with polarity. Semantics mirror
/// `eval_guard`: Eq/Neq/In/Gt/Lt/Exists are false when the path is
/// missing; their negations are true when missing.
#[derive(Debug, Clone)]
enum Literal {
    Exists {
        path: String,
        negated: bool,
    },
    Eq {
        path: String,
        value: Value,
        negated: bool,
    },
    Neq {
        path: String,
        value: Value,
        negated: bool,
    },
    In {
        path: String,
        values: Vec<Value>,
        negated: bool,
    },
    Gt {
        path: String,
        value: f64,
        negated: bool,
    },
    Lt {
        path: String,
        value: f64,
        negated: bool,
    },
    Const(bool),
}

impl Literal {
    fn path(&self) -> Option<&str> {
        match self {
            Literal::Exists { path, .. }
            | Literal::Eq { path, .. }
            | Literal::Neq { path, .. }
            | Literal::In { path, .. }
            | Literal::Gt { path, .. }
            | Literal::Lt { path, .. } => Some(path),
            Literal::Const(_) => None,
        }
    }
    /// True when the literal holds if the path is missing.
    fn holds_when_missing(&self) -> bool {
        match self {
            Literal::Exists { negated, .. } => *negated,
            Literal::Eq { negated, .. }
            | Literal::Neq { negated, .. }
            | Literal::In { negated, .. }
            | Literal::Gt { negated, .. }
            | Literal::Lt { negated, .. } => *negated,
            Literal::Const(b) => *b,
        }
    }
}

const MAX_DNF_TERMS: usize = 512;

/// DNF terms of a guard (each term a conjunction of literals), or
/// None when expansion exceeds the bound.
fn guard_dnf(guard: &Guard, negated: bool) -> Option<Vec<Vec<Literal>>> {
    match guard {
        Guard::Always => Some(vec![vec![Literal::Const(!negated)]]),
        Guard::Exists { path } => Some(vec![vec![Literal::Exists {
            path: path.clone(),
            negated,
        }]]),
        Guard::Eq { path, value } => Some(vec![vec![Literal::Eq {
            path: path.clone(),
            value: value.clone(),
            negated,
        }]]),
        Guard::Neq { path, value } => Some(vec![vec![Literal::Neq {
            path: path.clone(),
            value: value.clone(),
            negated,
        }]]),
        Guard::In { path, values } => Some(vec![vec![Literal::In {
            path: path.clone(),
            values: values.clone(),
            negated,
        }]]),
        Guard::Gt { path, value } => Some(vec![vec![Literal::Gt {
            path: path.clone(),
            value: *value,
            negated,
        }]]),
        Guard::Lt { path, value } => Some(vec![vec![Literal::Lt {
            path: path.clone(),
            value: *value,
            negated,
        }]]),
        Guard::Not { arg } => guard_dnf(arg, !negated),
        Guard::AllOf { args } => {
            if negated {
                // ¬(a∧b) = ¬a ∨ ¬b
                let mut terms = Vec::new();
                for arg in args {
                    terms.extend(guard_dnf(arg, true)?);
                    if terms.len() > MAX_DNF_TERMS {
                        return None;
                    }
                }
                if args.is_empty() {
                    terms.push(vec![Literal::Const(false)]);
                }
                Some(terms)
            } else {
                dnf_and(args, false)
            }
        }
        Guard::AnyOf { args } => {
            if negated {
                dnf_and(args, true)
            } else {
                let mut terms = Vec::new();
                for arg in args {
                    terms.extend(guard_dnf(arg, false)?);
                    if terms.len() > MAX_DNF_TERMS {
                        return None;
                    }
                }
                if args.is_empty() {
                    terms.push(vec![Literal::Const(false)]);
                }
                Some(terms)
            }
        }
    }
}

fn dnf_and(args: &[Guard], negated: bool) -> Option<Vec<Vec<Literal>>> {
    let mut terms: Vec<Vec<Literal>> = vec![Vec::new()];
    for arg in args {
        let sub = guard_dnf(arg, negated)?;
        let mut next = Vec::new();
        for base in &terms {
            for extra in &sub {
                let mut merged = base.clone();
                merged.extend(extra.iter().cloned());
                next.push(merged);
                if next.len() > MAX_DNF_TERMS {
                    return None;
                }
            }
        }
        terms = next;
    }
    Some(terms)
}

fn scalar_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        _ => a == b && std::mem::discriminant(a) == std::mem::discriminant(b),
    }
}

/// Does a present value `v` satisfy the literal?
fn literal_holds_present(lit: &Literal, v: &Value) -> bool {
    match lit {
        Literal::Exists { negated, .. } => !negated,
        Literal::Eq { value, negated, .. } => scalar_eq(v, value) != *negated,
        Literal::Neq { value, negated, .. } => (!scalar_eq(v, value)) != *negated,
        Literal::In {
            values, negated, ..
        } => values.iter().any(|c| scalar_eq(v, c)) != *negated,
        Literal::Gt { value, negated, .. } => {
            (v.as_f64().map(|n| n > *value).unwrap_or(false)) != *negated
        }
        Literal::Lt { value, negated, .. } => {
            (v.as_f64().map(|n| n < *value).unwrap_or(false)) != *negated
        }
        Literal::Const(b) => *b,
    }
}

/// Declared param type for `/params/<name>` paths (exact param, not
/// a nested field — nested fields of object params are untyped).
fn param_type_of(def: &TemplateDefinition, path: &str) -> Option<ParamType> {
    let rest = path.strip_prefix("/params/")?;
    if rest.contains('/') {
        return None;
    }
    def.params
        .iter()
        .find(|p| p.name == rest)
        .map(|p| p.param_type)
}

fn value_matches_param_type(t: ParamType, v: &Value) -> bool {
    match t {
        ParamType::String => v.is_string(),
        ParamType::Number => v.is_number(),
        ParamType::Integer => {
            v.as_i64().is_some() || v.as_f64().map(|n| n.fract() == 0.0).unwrap_or(false)
        }
        ParamType::Boolean => v.is_boolean(),
        ParamType::Object => v.is_object(),
        ParamType::Array => v.is_array(),
        ParamType::SecretRef => v.is_object(),
    }
}

/// Can the literals on one path be satisfied simultaneously?
/// Assignment is either "missing" or a present JSON value; a
/// declared param type restricts present values (a required param
/// with a default is always present — but runtime params may omit
/// optional ones, so missing stays possible unless required).
fn path_literals_satisfiable(def: &TemplateDefinition, path: &str, lits: &[&Literal]) -> bool {
    // Missing assignment.
    let param = path
        .strip_prefix("/params/")
        .filter(|rest| !rest.contains('/'))
        .and_then(|name| def.params.iter().find(|p| p.name == name));
    let always_present = param
        .map(|p| p.required || p.default.is_some())
        .unwrap_or(false);
    if !always_present && lits.iter().all(|l| l.holds_when_missing()) {
        return true;
    }
    if lits
        .iter()
        .any(|l| matches!(l, Literal::Exists { negated: true, .. }))
    {
        // Present assignment impossible; missing handled above.
        return false;
    }
    let ptype = param_type_of(def, path);
    // Candidate present values: every Eq/In literal value, numeric
    // interval witnesses, and generic sentinels per JSON type.
    let mut candidates: Vec<Value> = Vec::new();
    for lit in lits {
        match lit {
            Literal::Eq { value, .. } => candidates.push(value.clone()),
            Literal::In { values, .. } => candidates.extend(values.iter().cloned()),
            _ => {}
        }
    }
    // Numeric interval from Gt/Lt (and negations).
    let (mut lo, mut lo_strict) = (f64::NEG_INFINITY, false);
    let (mut hi, mut hi_strict) = (f64::INFINITY, false);
    for lit in lits {
        match lit {
            Literal::Gt {
                value,
                negated: false,
                ..
            } => {
                if *value > lo || (*value == lo && !lo_strict) {
                    lo = *value;
                    lo_strict = true;
                }
            }
            Literal::Gt {
                value,
                negated: true,
                ..
            } => {
                // ¬(n > v): n ≤ v, or non-number/missing (present
                // non-number handled by sentinels).
                if *value < hi {
                    hi = *value;
                    hi_strict = false;
                }
            }
            Literal::Lt {
                value,
                negated: false,
                ..
            } => {
                if *value < hi || (*value == hi && !hi_strict) {
                    hi = *value;
                    hi_strict = true;
                }
            }
            Literal::Lt {
                value,
                negated: true,
                ..
            } if *value > lo => {
                lo = *value;
                lo_strict = false;
            }
            _ => {}
        }
    }
    if lo < hi || (lo == hi && !lo_strict && !hi_strict && lo.is_finite()) {
        let witness = if lo.is_finite() && hi.is_finite() {
            (lo + hi) / 2.0
        } else if lo.is_finite() {
            lo + 1.0
        } else if hi.is_finite() {
            hi - 1.0
        } else {
            0.0
        };
        if let Some(n) = serde_json::Number::from_f64(witness) {
            candidates.push(Value::Number(n));
        }
        // A few neighbours to dodge Neq exclusions.
        for delta in [0.5, -0.5, 2.0, -2.0, 100.0] {
            if let Some(n) = serde_json::Number::from_f64(witness + delta) {
                candidates.push(Value::Number(n));
            }
        }
    }
    candidates.push(Value::String("\u{1}raxor-guard-witness".into()));
    candidates.push(Value::Bool(true));
    candidates.push(Value::Bool(false));
    candidates.push(Value::Null);
    candidates.push(serde_json::json!(0));
    candidates.push(serde_json::json!({}));
    candidates.push(serde_json::json!([]));

    candidates.iter().any(|cand| {
        if let Some(t) = ptype {
            if !value_matches_param_type(t, cand) {
                return false;
            }
        }
        lits.iter().all(|l| literal_holds_present(l, cand))
    })
}

fn term_satisfiable(def: &TemplateDefinition, term: &[Literal]) -> bool {
    if term.iter().any(|l| matches!(l, Literal::Const(false))) {
        return false;
    }
    let mut by_path: HashMap<&str, Vec<&Literal>> = HashMap::new();
    for lit in term {
        if let Some(path) = lit.path() {
            by_path.entry(path).or_default().push(lit);
        }
    }
    by_path
        .iter()
        .all(|(path, lits)| path_literals_satisfiable(def, path, lits))
}

fn guard_satisfiable(def: &TemplateDefinition, guard: &Guard, negated: bool) -> Option<bool> {
    let terms = guard_dnf(guard, negated)?;
    Some(terms.iter().any(|t| term_satisfiable(def, t)))
}

fn guard_satisfiability(def: &TemplateDefinition, guard: &Guard) -> GuardVerdict {
    match (
        guard_satisfiable(def, guard, false),
        guard_satisfiable(def, guard, true),
    ) {
        (Some(false), _) => GuardVerdict::Unsatisfiable,
        (Some(true), Some(false)) => GuardVerdict::Tautology,
        (Some(true), _) => GuardVerdict::Satisfiable,
        _ => GuardVerdict::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::template::{
        latest_file_first_row_definition, ParamSpec, RetrySpec, TemplateArc, TemplateBounds,
        TemplatePlace, TemplateTransition, TEMPLATE_SCHEMA_VERSION,
    };
    use serde_json::json;

    fn place(key: &str, start: bool, end: bool) -> TemplatePlace {
        TemplatePlace {
            key: key.into(),
            label: None,
            is_start: start,
            is_end: end,
            color_set: None,
        }
    }
    fn transition(key: &str, handler: &str) -> TemplateTransition {
        TemplateTransition {
            key: key.into(),
            label: None,
            handler_key: handler.into(),
            handler_schema_version: 1,
            args: json!({}),
            guard: Guard::Always,
            join: JoinPolicyV1::default(),
            retry: RetrySpec::default(),
            output_mappings: vec![],
            error_place: None,
            delay_ms: None,
            timeout_ms: None,
            resources: None,
            handler_pin: None,
        }
    }
    fn arc(from: &str, to: &str) -> TemplateArc {
        TemplateArc {
            from: from.into(),
            to: to.into(),
            read: false,
        }
    }
    fn def(
        places: Vec<TemplatePlace>,
        transitions: Vec<TemplateTransition>,
        arcs: Vec<TemplateArc>,
    ) -> TemplateDefinition {
        TemplateDefinition {
            schema_version: TEMPLATE_SCHEMA_VERSION.into(),
            params: vec![],
            places,
            transitions,
            arcs,
            bounds: TemplateBounds::default(),
            resource_policy: None,
        }
    }
    fn codes(report: &AnalysisReport) -> Vec<&str> {
        report.findings.iter().map(|f| f.code.as_str()).collect()
    }

    #[test]
    fn seeded_latest_file_net_is_clean() {
        let report = analyze_template(&latest_file_first_row_definition(".", false));
        assert_eq!(report.summary.errors, 0, "{:?}", report.findings);
        assert!(report.summary.publishable);
        assert!(report.summary.completion_reachable);
    }

    #[test]
    fn unreachable_and_no_path_to_end_are_errors() {
        let d = def(
            vec![
                place("start", true, false),
                place("mid", false, false),
                place("done", false, true),
                place("orphan", false, false),
            ],
            vec![transition("t1", "builtin.map")],
            vec![arc("start", "t1"), arc("t1", "mid")],
        );
        let report = analyze_template(&d);
        assert!(codes(&report).contains(&"unreachable_place"));
        assert!(codes(&report).contains(&"no_path_to_end"));
        assert!(!report.summary.publishable);
    }

    #[test]
    fn deadlock_when_join_input_never_arrives() {
        // t_join needs a+b; only a is ever produced.
        let d = def(
            vec![
                place("start", true, false),
                place("a", false, false),
                place("b", false, false),
                place("done", false, true),
            ],
            vec![
                transition("t_fork", "builtin.map"),
                transition("t_join", "builtin.join"),
            ],
            vec![
                arc("start", "t_fork"),
                arc("t_fork", "a"),
                arc("a", "t_join"),
                arc("b", "t_join"),
                arc("t_join", "done"),
            ],
        );
        let report = analyze_template(&d);
        assert!(
            codes(&report).contains(&"deadlock"),
            "{:?}",
            report.findings
        );
        assert!(!report.summary.completion_reachable);
    }

    #[test]
    fn unbounded_cycle_is_flagged() {
        // t_loop consumes a, produces a + b: b accumulates forever,
        // done is reachable via t_exit competing for a.
        let d = def(
            vec![
                place("start", true, false),
                place("a", false, false),
                place("b", false, false),
                place("done", false, true),
            ],
            vec![
                transition("t_in", "builtin.map"),
                transition("t_loop", "builtin.map"),
                transition("t_exit", "builtin.map"),
                transition("t_drain", "builtin.map"),
            ],
            vec![
                arc("start", "t_in"),
                arc("t_in", "a"),
                arc("a", "t_loop"),
                arc("t_loop", "a"),
                arc("t_loop", "b"),
                arc("a", "t_exit"),
                arc("t_exit", "done"),
                arc("b", "t_drain"),
                arc("t_drain", "done"),
            ],
        );
        let report = analyze_template(&d);
        assert!(
            codes(&report).contains(&"unbounded_place"),
            "{:?}",
            report.findings
        );
    }

    #[test]
    fn guard_contradictions_are_unsatisfiable() {
        let mut t = transition("t1", "builtin.map");
        t.guard = Guard::AllOf {
            args: vec![
                Guard::Eq {
                    path: "/params/mode".into(),
                    value: json!("fast"),
                },
                Guard::Eq {
                    path: "/params/mode".into(),
                    value: json!("slow"),
                },
            ],
        };
        let mut d = def(
            vec![place("start", true, false), place("done", false, true)],
            vec![t],
            vec![arc("start", "t1"), arc("t1", "done")],
        );
        d.params = vec![ParamSpec {
            name: "mode".into(),
            param_type: ParamType::String,
            required: true,
            default: None,
            description: None,
        }];
        let report = analyze_template(&d);
        assert!(codes(&report).contains(&"guard_unsatisfiable"));

        // Numeric interval contradiction.
        let mut t2 = transition("t1", "builtin.map");
        t2.guard = Guard::AllOf {
            args: vec![
                Guard::Gt {
                    path: "/tokens/start/n".into(),
                    value: 10.0,
                },
                Guard::Lt {
                    path: "/tokens/start/n".into(),
                    value: 5.0,
                },
            ],
        };
        let d2 = def(
            vec![place("start", true, false), place("done", false, true)],
            vec![t2],
            vec![arc("start", "t1"), arc("t1", "done")],
        );
        assert!(codes(&analyze_template(&d2)).contains(&"guard_unsatisfiable"));

        // Type contradiction: boolean param eq string.
        let mut t3 = transition("t1", "builtin.map");
        t3.guard = Guard::Eq {
            path: "/params/flag".into(),
            value: json!("yes"),
        };
        let mut d3 = def(
            vec![place("start", true, false), place("done", false, true)],
            vec![t3],
            vec![arc("start", "t1"), arc("t1", "done")],
        );
        d3.params = vec![ParamSpec {
            name: "flag".into(),
            param_type: ParamType::Boolean,
            required: true,
            default: None,
            description: None,
        }];
        assert!(codes(&analyze_template(&d3)).contains(&"guard_unsatisfiable"));

        // Satisfiable guard is not flagged.
        let mut t4 = transition("t1", "builtin.map");
        t4.guard = Guard::AnyOf {
            args: vec![
                Guard::Eq {
                    path: "/params/mode".into(),
                    value: json!("fast"),
                },
                Guard::Eq {
                    path: "/params/mode".into(),
                    value: json!("slow"),
                },
            ],
        };
        let mut d4 = d.clone();
        d4.transitions = vec![t4];
        assert!(!codes(&analyze_template(&d4)).contains(&"guard_unsatisfiable"));
    }

    #[test]
    fn join_and_effect_warnings() {
        let mut t = transition("t_agent", "raxor.agent_task");
        t.retry.max_attempts = 3;
        t.join = JoinPolicyV1::Any {
            cancel_remaining: false,
            on_all_failed: Default::default(),
        };
        let d = def(
            vec![
                place("start", true, false),
                place("a", false, false),
                place("b", false, false),
                place("done", false, true),
            ],
            vec![transition("t_fork", "builtin.map"), t],
            vec![
                arc("start", "t_fork"),
                arc("t_fork", "a"),
                arc("t_fork", "b"),
                arc("a", "t_agent"),
                arc("b", "t_agent"),
                arc("t_agent", "done"),
            ],
        );
        let report = analyze_template(&d);
        let c = codes(&report);
        assert!(c.contains(&"join_leftover_tokens"), "{c:?}");
        assert!(c.contains(&"external_without_error_place"), "{c:?}");
        assert_eq!(report.summary.approval_transitions, vec!["t_agent"]);
    }

    #[test]
    fn secret_flow_is_error() {
        let mut t = transition("t1", "builtin.map");
        t.output_mappings = vec![crate::template::Mapping {
            to: "/leaked".into(),
            from: Some("/params/api_key".into()),
            literal: None,
        }];
        let mut d = def(
            vec![place("start", true, false), place("done", false, true)],
            vec![t],
            vec![arc("start", "t1"), arc("t1", "done")],
        );
        d.params = vec![ParamSpec {
            name: "api_key".into(),
            param_type: ParamType::SecretRef,
            required: true,
            default: None,
            description: None,
        }];
        let report = analyze_template(&d);
        assert!(codes(&report).contains(&"secret_flow_to_token"));
        assert!(!report.summary.publishable);
    }

    #[test]
    fn fork_join_completes() {
        let d = def(
            vec![
                place("start", true, false),
                place("a", false, false),
                place("b", false, false),
                place("done", false, true),
            ],
            vec![
                transition("t_fork", "builtin.map"),
                transition("t_join", "builtin.join"),
            ],
            vec![
                arc("start", "t_fork"),
                arc("t_fork", "a"),
                arc("t_fork", "b"),
                arc("a", "t_join"),
                arc("b", "t_join"),
                arc("t_join", "done"),
            ],
        );
        let report = analyze_template(&d);
        assert_eq!(report.summary.errors, 0, "{:?}", report.findings);
        assert!(report.summary.completion_reachable);
    }
    #[test]
    fn generated_nets_never_panic_and_report_is_consistent() {
        // Deterministic LCG-generated nets (property-style, no new
        // dependency): analysis is total and the summary agrees
        // with the findings on every generated net.
        let mut seed = 0x2545F491u64;
        let mut next = move || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 33) as usize
        };
        for _ in 0..300 {
            let n_places = 2 + next() % 6;
            let n_trans = 1 + next() % 6;
            let places: Vec<TemplatePlace> = (0..n_places)
                .map(|i| place(&format!("p{i}"), i == 0, i == n_places - 1))
                .collect();
            let transitions: Vec<TemplateTransition> = (0..n_trans)
                .map(|i| {
                    let mut t = transition(
                        &format!("t{i}"),
                        ["builtin.map", "builtin.join", "raxor.agent_task"][next() % 3],
                    );
                    t.join = match next() % 4 {
                        0 => JoinPolicyV1::default(),
                        1 => JoinPolicyV1::Any {
                            cancel_remaining: next() % 2 == 0,
                            on_all_failed: Default::default(),
                        },
                        2 => JoinPolicyV1::Quorum {
                            min_count: 1 + (next() % 3) as u32,
                            cancel_remaining: next() % 2 == 0,
                            on_quorum_unreachable: Default::default(),
                        },
                        _ => JoinPolicyV1::BestEffort {
                            deadline_ms: None,
                            cancel_remaining: next() % 2 == 0,
                            on_all_failed: Default::default(),
                            on_deadline_no_success: Default::default(),
                        },
                    };
                    t
                })
                .collect();
            let mut arcs = Vec::new();
            for t in &transitions {
                for _ in 0..1 + next() % 3 {
                    arcs.push(arc(&format!("p{}", next() % n_places), &t.key));
                }
                for _ in 0..1 + next() % 3 {
                    arcs.push(arc(&t.key, &format!("p{}", next() % n_places)));
                }
            }
            arcs.sort_by(|a, b| (&a.from, &a.to).cmp(&(&b.from, &b.to)));
            arcs.dedup_by(|a, b| a.from == b.from && a.to == b.to);
            let report = analyze_template(&def(places, transitions, arcs));
            let errors = report
                .findings
                .iter()
                .filter(|f| f.severity == Severity::Error)
                .count();
            assert_eq!(errors, report.summary.errors);
            assert_eq!(report.summary.publishable, errors == 0);
            if report.summary.completion_reachable {
                assert!(!codes(&report).contains(&"no_completion_path"));
            }
        }
    }
}
