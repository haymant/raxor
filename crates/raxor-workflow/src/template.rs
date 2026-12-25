//! Typed executable workflow templates (WORKFLOW-ADR §5–§7, Slice 1).
//!
//! A template is versioned JSON with a typed Rust representation. It is
//! data, never code: transitions name a registered handler key + schema
//! version, guards are the §6.3 typed AST (never a source string), and
//! mappings are field-copy / literal only. This module is pure: schema,
//! validation, guard/mapping evaluation, join decisions, the handler
//! registry, and the deterministic builtin handler bodies. Persistence,
//! scheduling, and retries live in `raxor-server`.
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};

pub const TEMPLATE_SCHEMA_VERSION: &str = "raxor.workflow-template.v1";

// Bounds (§6.2/§13): hard caps regardless of declared template bounds.
pub const MAX_PLACES: usize = 128;
pub const MAX_TRANSITIONS: usize = 128;
pub const MAX_ARCS: usize = 512;
pub const MAX_PARAMS: usize = 64;
pub const MAX_GUARD_DEPTH: usize = 16;
pub const MAX_GUARD_NODES: usize = 128;
pub const MAX_GUARD_STRING: usize = 1024;
pub const MAX_GUARD_ARRAY: usize = 64;
pub const MAX_TEMPLATE_BYTES: usize = 256 * 1024;
pub const MAX_ATTEMPTS: u32 = 5;
pub const MAX_BACKOFF_MS: u64 = 60_000;
pub const MAX_DELAY_MS: u64 = 60_000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TemplateError {
    pub code: String,
    pub message: String,
    pub path: String,
}
impl TemplateError {
    fn new(code: &str, path: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            path: path.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParamType {
    String,
    Number,
    Integer,
    Boolean,
    Object,
    Array,
    /// Value must be `{"secret_ref": "<server-side reference>"}`; the
    /// plaintext secret never appears in a template, run, or event.
    SecretRef,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParamSpec {
    pub name: String,
    #[serde(rename = "type")]
    pub param_type: ParamType,
    #[serde(default)]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TemplatePlace {
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default)]
    pub is_start: bool,
    #[serde(default)]
    pub is_end: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_set: Option<String>,
}

/// Guard v1 (§6.3): exact discriminated AST. `value`/`values` must be
/// JSON scalars (null/bool/number/string), enforced in validation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Guard {
    #[default]
    Always,
    Exists {
        path: String,
    },
    Eq {
        path: String,
        value: Value,
    },
    Neq {
        path: String,
        value: Value,
    },
    In {
        path: String,
        values: Vec<Value>,
    },
    Gt {
        path: String,
        value: f64,
    },
    Lt {
        path: String,
        value: f64,
    },
    AllOf {
        args: Vec<Guard>,
    },
    AnyOf {
        args: Vec<Guard>,
    },
    Not {
        arg: Box<Guard>,
    },
}

/// Mapping v1 (§6.3): copy from an input token/parameter JSON Pointer,
/// or a literal constant. Exactly one of `from`/`literal`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Mapping {
    /// Output JSON Pointer (RFC 6901); `""` replaces the whole output.
    pub to: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub literal: Option<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OnFailure {
    #[default]
    Fail,
    EmitPartial,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OnAllFailed {
    #[default]
    Fail,
    EmitEmpty,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OnQuorumUnreachable {
    #[default]
    Fail,
    EmitPartial,
}

/// Join policy (§7.2): typed object pinned in the template revision.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum JoinPolicyV1 {
    All {
        #[serde(default)]
        on_failure: OnFailure,
    },
    Any {
        #[serde(default)]
        cancel_remaining: bool,
        #[serde(default)]
        on_all_failed: OnAllFailed,
    },
    Quorum {
        min_count: u32,
        #[serde(default)]
        cancel_remaining: bool,
        #[serde(default)]
        on_quorum_unreachable: OnQuorumUnreachable,
    },
    BestEffort {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        deadline_ms: Option<u64>,
        #[serde(default)]
        cancel_remaining: bool,
        #[serde(default)]
        on_all_failed: OnAllFailed,
        #[serde(default)]
        on_deadline_no_success: OnAllFailed,
    },
}
impl Default for JoinPolicyV1 {
    fn default() -> Self {
        JoinPolicyV1::All {
            on_failure: OnFailure::Fail,
        }
    }
}
impl JoinPolicyV1 {
    pub fn cancel_remaining(&self) -> bool {
        match self {
            JoinPolicyV1::All { .. } => false,
            JoinPolicyV1::Any {
                cancel_remaining, ..
            }
            | JoinPolicyV1::Quorum {
                cancel_remaining, ..
            }
            | JoinPolicyV1::BestEffort {
                cancel_remaining, ..
            } => *cancel_remaining,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RetrySpec {
    #[serde(default = "one")]
    pub max_attempts: u32,
    #[serde(default)]
    pub backoff_ms: u64,
}
fn one() -> u32 {
    1
}
impl Default for RetrySpec {
    fn default() -> Self {
        Self {
            max_attempts: 1,
            backoff_ms: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TemplateTransition {
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub handler_key: String,
    #[serde(default = "one")]
    pub handler_schema_version: u32,
    #[serde(default)]
    pub args: Value,
    #[serde(default)]
    pub guard: Guard,
    #[serde(default)]
    pub join: JoinPolicyV1,
    #[serde(default)]
    pub retry: RetrySpec,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub output_mappings: Vec<Mapping>,
    /// Place a failure token routes to instead of failing the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_place: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delay_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

/// Bipartite arc: place -> transition (consume) or transition -> place
/// (produce). `read` arcs inspect a token without consuming it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TemplateArc {
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub read: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TemplateBounds {
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
    #[serde(default)]
    pub max_dynamic_nodes: u32,
    #[serde(default)]
    pub max_depth: u32,
}
fn default_max_tokens() -> u32 {
    1024
}
impl Default for TemplateBounds {
    fn default() -> Self {
        Self {
            max_tokens: default_max_tokens(),
            max_dynamic_nodes: 0,
            max_depth: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TemplateDefinition {
    pub schema_version: String,
    #[serde(default)]
    pub params: Vec<ParamSpec>,
    pub places: Vec<TemplatePlace>,
    pub transitions: Vec<TemplateTransition>,
    pub arcs: Vec<TemplateArc>,
    #[serde(default)]
    pub bounds: TemplateBounds,
}

impl TemplateDefinition {
    pub fn place(&self, key: &str) -> Option<&TemplatePlace> {
        self.places.iter().find(|p| p.key == key)
    }
    pub fn transition(&self, key: &str) -> Option<&TemplateTransition> {
        self.transitions.iter().find(|t| t.key == key)
    }
    /// Consuming input places of a transition, in arc declaration order.
    pub fn inputs_of(&self, transition_key: &str) -> Vec<String> {
        self.arcs
            .iter()
            .filter(|a| a.to == transition_key && !a.read)
            .map(|a| a.from.clone())
            .collect()
    }
    pub fn read_inputs_of(&self, transition_key: &str) -> Vec<String> {
        self.arcs
            .iter()
            .filter(|a| a.to == transition_key && a.read)
            .map(|a| a.from.clone())
            .collect()
    }
    pub fn outputs_of(&self, transition_key: &str) -> Vec<String> {
        self.arcs
            .iter()
            .filter(|a| a.from == transition_key)
            .map(|a| a.to.clone())
            .collect()
    }
    pub fn start_places(&self) -> Vec<&TemplatePlace> {
        self.places.iter().filter(|p| p.is_start).collect()
    }
    pub fn is_end(&self, place_key: &str) -> bool {
        self.place(place_key).map(|p| p.is_end).unwrap_or(false)
    }
}

// ---------- handler registry (§6.3) ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectClass {
    Pure,
    LocalIdempotent,
    ExternalNonIdempotent,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HandlerSpec {
    pub handler_key: String,
    pub schema_version: u32,
    pub input_schema: Value,
    pub output_schema: Value,
    pub effect_class: EffectClass,
    pub supports_cancel: bool,
    pub retryable_error_classes: Vec<String>,
}

/// Server-owned registry. A published template pins key + schema
/// version; an unavailable exact contract fails validation/startup
/// visibly, never silently substitutes another version.
pub fn handler_registry() -> Vec<HandlerSpec> {
    let obj = json!({"type": "object"});
    vec![
        HandlerSpec {
            handler_key: "builtin.validate".into(),
            schema_version: 1,
            input_schema: obj.clone(),
            output_schema: obj.clone(),
            effect_class: EffectClass::Pure,
            supports_cancel: true,
            retryable_error_classes: vec![],
        },
        HandlerSpec {
            handler_key: "builtin.map".into(),
            schema_version: 1,
            input_schema: obj.clone(),
            output_schema: obj.clone(),
            effect_class: EffectClass::Pure,
            supports_cancel: true,
            retryable_error_classes: vec![],
        },
        HandlerSpec {
            handler_key: "builtin.join".into(),
            schema_version: 1,
            input_schema: obj.clone(),
            output_schema: json!({"type":"object","required":["results","count"]}),
            effect_class: EffectClass::Pure,
            supports_cancel: true,
            retryable_error_classes: vec![],
        },
        HandlerSpec {
            handler_key: "builtin.copy_artifact".into(),
            schema_version: 1,
            input_schema: obj.clone(),
            output_schema: json!({"type":"object","required":["artifact_id"]}),
            effect_class: EffectClass::LocalIdempotent,
            supports_cancel: true,
            retryable_error_classes: vec!["artifact_not_found".into()],
        },
        HandlerSpec {
            // Registered now so templates can pin it; execution is the
            // Pilot slice (ACP agent task). Until then it fails typed.
            handler_key: "raxor.agent_task".into(),
            schema_version: 1,
            input_schema: obj.clone(),
            output_schema: obj,
            effect_class: EffectClass::ExternalNonIdempotent,
            supports_cancel: true,
            retryable_error_classes: vec![],
        },
    ]
}

pub fn lookup_handler(key: &str, schema_version: u32) -> Option<HandlerSpec> {
    handler_registry()
        .into_iter()
        .find(|h| h.handler_key == key && h.schema_version == schema_version)
}

// ---------- canonical JSON + content hash ----------

/// Canonical JSON: object keys sorted recursively, no whitespace.
pub fn canonical_json(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<&String, &Value> = map.iter().collect();
            let parts: Vec<String> = sorted
                .iter()
                .map(|(k, v)| format!("{}:{}", Value::String((*k).clone()), canonical_json(v)))
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(canonical_json).collect();
            format!("[{}]", parts.join(","))
        }
        other => other.to_string(),
    }
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// Immutable revision content hash over the canonical definition.
pub fn template_content_hash(def: &TemplateDefinition) -> String {
    let v = serde_json::to_value(def).unwrap_or(Value::Null);
    sha256_hex(canonical_json(&v).as_bytes())
}

// ---------- JSON Pointer (§6.3) ----------

fn unescape_pointer_segment(seg: &str) -> Option<String> {
    if seg.contains('~') {
        // RFC 6901: only ~0 and ~1 are valid escapes.
        let mut out = String::with_capacity(seg.len());
        let mut chars = seg.chars();
        while let Some(c) = chars.next() {
            if c == '~' {
                match chars.next() {
                    Some('0') => out.push('~'),
                    Some('1') => out.push('/'),
                    _ => return None,
                }
            } else {
                out.push(c);
            }
        }
        Some(out)
    } else {
        Some(seg.to_string())
    }
}

/// Parse an RFC 6901 pointer into segments. `""` = whole document.
pub fn parse_pointer(pointer: &str) -> Option<Vec<String>> {
    if pointer.is_empty() {
        return Some(vec![]);
    }
    if !pointer.starts_with('/') {
        return None;
    }
    pointer[1..]
        .split('/')
        .map(unescape_pointer_segment)
        .collect()
}

fn resolve_segments<'a>(root: &'a Value, segments: &[String]) -> Option<&'a Value> {
    let mut cur = root;
    for seg in segments {
        cur = match cur {
            Value::Object(map) => map.get(seg)?,
            Value::Array(items) => items.get(seg.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(cur)
}

/// Evaluation context: declared params + input token payloads by place.
pub struct EvalContext<'a> {
    pub params: &'a Value,
    pub tokens: &'a HashMap<String, Value>,
}

impl EvalContext<'_> {
    /// Resolve a §6.3 pointer rooted at /params/... or
    /// /tokens/<input-place-key>/...; anything else is missing.
    pub fn resolve(&self, pointer: &str) -> Option<&Value> {
        let segments = parse_pointer(pointer)?;
        match segments.first().map(|s| s.as_str()) {
            Some("params") => resolve_segments(self.params, &segments[1..]),
            Some("tokens") => {
                let place = segments.get(1)?;
                let payload = self.tokens.get(place)?;
                resolve_segments(payload, &segments[2..])
            }
            _ => None,
        }
    }
}

fn is_scalar(v: &Value) -> bool {
    matches!(
        v,
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_)
    )
}

/// Equality requires matching JSON types; int/float are both numbers.
fn scalar_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        _ => a == b && std::mem::discriminant(a) == std::mem::discriminant(b),
    }
}

pub fn eval_guard(guard: &Guard, ctx: &EvalContext) -> bool {
    // Bounded by validated AST size; recursion depth <= MAX_GUARD_DEPTH
    // for validated templates, and evaluation itself is total.
    match guard {
        Guard::Always => true,
        Guard::Exists { path } => ctx.resolve(path).is_some(),
        Guard::Eq { path, value } => ctx
            .resolve(path)
            .map(|v| scalar_eq(v, value))
            .unwrap_or(false),
        Guard::Neq { path, value } => ctx
            .resolve(path)
            .map(|v| !scalar_eq(v, value))
            .unwrap_or(false),
        Guard::In { path, values } => ctx
            .resolve(path)
            .map(|v| values.iter().any(|cand| scalar_eq(v, cand)))
            .unwrap_or(false),
        Guard::Gt { path, value } => ctx
            .resolve(path)
            .and_then(|v| v.as_f64())
            .map(|n| n.is_finite() && value.is_finite() && n > *value)
            .unwrap_or(false),
        Guard::Lt { path, value } => ctx
            .resolve(path)
            .and_then(|v| v.as_f64())
            .map(|n| n.is_finite() && value.is_finite() && n < *value)
            .unwrap_or(false),
        Guard::AllOf { args } => args.iter().all(|g| eval_guard(g, ctx)),
        Guard::AnyOf { args } => args.iter().any(|g| eval_guard(g, ctx)),
        Guard::Not { arg } => !eval_guard(arg, ctx),
    }
}

/// Apply output mappings onto a handler output object. A copy from a
/// missing source is a typed mapping failure, not a silent null.
pub fn apply_mappings(
    mappings: &[Mapping],
    ctx: &EvalContext,
    output: Value,
) -> Result<Value, HandlerFailure> {
    let mut out = if output.is_object() {
        output
    } else {
        json!({ "value": output })
    };
    for m in mappings {
        let value = if let Some(from) = &m.from {
            ctx.resolve(from).cloned().ok_or_else(|| HandlerFailure {
                error_class: "mapping".into(),
                message: format!("mapping source {from} is missing"),
                retryable: false,
            })?
        } else {
            m.literal.clone().unwrap_or(Value::Null)
        };
        let segments = parse_pointer(&m.to).ok_or_else(|| HandlerFailure {
            error_class: "mapping".into(),
            message: format!("invalid output pointer {}", m.to),
            retryable: false,
        })?;
        if segments.is_empty() {
            out = value;
            continue;
        }
        let mut cur = &mut out;
        for seg in &segments[..segments.len() - 1] {
            if !cur.is_object() {
                *cur = json!({});
            }
            cur = cur
                .as_object_mut()
                .unwrap()
                .entry(seg.clone())
                .or_insert_with(|| json!({}));
        }
        if !cur.is_object() {
            *cur = json!({});
        }
        cur.as_object_mut()
            .unwrap()
            .insert(segments[segments.len() - 1].clone(), value);
    }
    Ok(out)
}

// ---------- join semantics (§7.2) ----------

#[derive(Debug, Clone, PartialEq)]
pub enum ChildStatus {
    Success(Value),
    Failed,
    Cancelled,
    Running,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChildOutcome {
    pub task_id: String,
    /// Accepted event sequence; success ordering key (task_id ties).
    pub sequence: i64,
    pub status: ChildStatus,
}

#[derive(Debug, Clone, PartialEq)]
pub enum JoinDecision {
    Pending,
    Complete {
        results: Vec<Value>,
        cancel_remaining: bool,
    },
    Failed {
        reason: String,
        cancel_remaining: bool,
    },
}

fn successes_sorted(outcomes: &[ChildOutcome]) -> Vec<Value> {
    let mut ok: Vec<&ChildOutcome> = outcomes
        .iter()
        .filter(|o| matches!(o.status, ChildStatus::Success(_)))
        .collect();
    ok.sort_by(|a, b| {
        a.sequence
            .cmp(&b.sequence)
            .then_with(|| a.task_id.cmp(&b.task_id))
    });
    ok.into_iter()
        .map(|o| match &o.status {
            ChildStatus::Success(v) => v.clone(),
            _ => unreachable!(),
        })
        .collect()
}

/// Pure §7.2 join decision. `child_count` is the declared child count;
/// outcomes may be shorter (not-yet-started children count as running).
/// `elapsed_ms` is time since the join started waiting (deadline).
pub fn evaluate_join(
    policy: &JoinPolicyV1,
    child_count: usize,
    outcomes: &[ChildOutcome],
    elapsed_ms: Option<u64>,
) -> JoinDecision {
    let successes = successes_sorted(outcomes);
    let terminal = outcomes
        .iter()
        .filter(|o| !matches!(o.status, ChildStatus::Running))
        .count();
    let running = child_count.saturating_sub(terminal);
    let all_terminal = terminal >= child_count;
    let any_failure = outcomes
        .iter()
        .any(|o| matches!(o.status, ChildStatus::Failed | ChildStatus::Cancelled));
    match policy {
        JoinPolicyV1::All { on_failure } => {
            if !all_terminal {
                return JoinDecision::Pending;
            }
            if any_failure {
                match on_failure {
                    OnFailure::Fail => JoinDecision::Failed {
                        reason: "join_all_child_failed".into(),
                        cancel_remaining: false,
                    },
                    OnFailure::EmitPartial => JoinDecision::Complete {
                        results: successes,
                        cancel_remaining: false,
                    },
                }
            } else {
                JoinDecision::Complete {
                    results: successes,
                    cancel_remaining: false,
                }
            }
        }
        JoinPolicyV1::Any {
            cancel_remaining,
            on_all_failed,
        } => {
            if !successes.is_empty() {
                return JoinDecision::Complete {
                    results: vec![successes[0].clone()],
                    cancel_remaining: *cancel_remaining,
                };
            }
            if all_terminal {
                return match on_all_failed {
                    OnAllFailed::Fail => JoinDecision::Failed {
                        reason: "join_any_all_failed".into(),
                        cancel_remaining: false,
                    },
                    OnAllFailed::EmitEmpty => JoinDecision::Complete {
                        results: vec![],
                        cancel_remaining: false,
                    },
                };
            }
            JoinDecision::Pending
        }
        JoinPolicyV1::Quorum {
            min_count,
            cancel_remaining,
            on_quorum_unreachable,
        } => {
            let min = *min_count as usize;
            if successes.len() >= min {
                return JoinDecision::Complete {
                    results: successes[..min].to_vec(),
                    cancel_remaining: *cancel_remaining,
                };
            }
            if successes.len() + running < min {
                return match on_quorum_unreachable {
                    OnQuorumUnreachable::Fail => JoinDecision::Failed {
                        reason: "join_quorum_unreachable".into(),
                        cancel_remaining: *cancel_remaining,
                    },
                    OnQuorumUnreachable::EmitPartial => JoinDecision::Complete {
                        results: successes,
                        cancel_remaining: *cancel_remaining,
                    },
                };
            }
            JoinDecision::Pending
        }
        JoinPolicyV1::BestEffort {
            deadline_ms,
            cancel_remaining,
            on_all_failed,
            on_deadline_no_success,
        } => {
            if all_terminal {
                if !successes.is_empty() {
                    return JoinDecision::Complete {
                        results: successes,
                        cancel_remaining: false,
                    };
                }
                return match on_all_failed {
                    OnAllFailed::Fail => JoinDecision::Failed {
                        reason: "join_best_effort_all_failed".into(),
                        cancel_remaining: false,
                    },
                    OnAllFailed::EmitEmpty => JoinDecision::Complete {
                        results: vec![],
                        cancel_remaining: false,
                    },
                };
            }
            if let (Some(deadline), Some(elapsed)) = (deadline_ms, elapsed_ms) {
                if elapsed >= *deadline {
                    if !successes.is_empty() {
                        return JoinDecision::Complete {
                            results: successes,
                            cancel_remaining: *cancel_remaining,
                        };
                    }
                    return match on_deadline_no_success {
                        OnAllFailed::Fail => JoinDecision::Failed {
                            reason: "join_best_effort_deadline_no_success".into(),
                            cancel_remaining: *cancel_remaining,
                        },
                        OnAllFailed::EmitEmpty => JoinDecision::Complete {
                            results: vec![],
                            cancel_remaining: *cancel_remaining,
                        },
                    };
                }
            }
            JoinDecision::Pending
        }
    }
}

// ---------- deterministic builtin handlers ----------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HandlerFailure {
    pub error_class: String,
    pub message: String,
    pub retryable: bool,
}

fn merged_input(inputs: &[(String, Value)]) -> Value {
    if inputs.len() == 1 {
        inputs[0].1.clone()
    } else {
        let mut map = Map::new();
        for (place, payload) in inputs {
            map.insert(place.clone(), payload.clone());
        }
        json!({ "inputs": Value::Object(map) })
    }
}

/// Pure builtin handler bodies. `builtin.copy_artifact` and
/// `raxor.agent_task` need server state and are dispatched by the
/// server; calling them here is a typed failure.
pub fn execute_builtin(
    handler_key: &str,
    args: &Value,
    inputs: &[(String, Value)],
    ctx: &EvalContext,
) -> Result<Value, HandlerFailure> {
    match handler_key {
        "builtin.validate" => {
            let required = args
                .get("required_pointers")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            for p in &required {
                let Some(path) = p.as_str() else {
                    return Err(HandlerFailure {
                        error_class: "validation".into(),
                        message: "required_pointers entries must be strings".into(),
                        retryable: false,
                    });
                };
                if ctx.resolve(path).is_none() {
                    return Err(HandlerFailure {
                        error_class: "validation".into(),
                        message: format!("required pointer {path} is missing"),
                        retryable: false,
                    });
                }
            }
            let equals = args
                .get("equals")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            for e in &equals {
                let path = e.get("path").and_then(|v| v.as_str()).unwrap_or("");
                let want = e.get("value").cloned().unwrap_or(Value::Null);
                match ctx.resolve(path) {
                    Some(got) if scalar_eq(got, &want) => {}
                    _ => {
                        return Err(HandlerFailure {
                            error_class: "validation".into(),
                            message: format!("pointer {path} does not equal expected value"),
                            retryable: false,
                        });
                    }
                }
            }
            let mut out = merged_input(inputs);
            if let Some(obj) = out.as_object_mut() {
                obj.insert("validated".into(), json!(true));
            }
            Ok(out)
        }
        "builtin.map" => {
            let mut out = merged_input(inputs);
            if !out.is_object() {
                out = json!({ "value": out });
            }
            if let Some(set) = args.get("set").and_then(|v| v.as_object()) {
                for (k, v) in set {
                    out.as_object_mut().unwrap().insert(k.clone(), v.clone());
                }
            }
            Ok(out)
        }
        "builtin.join" => {
            // Inputs arrive in declared input-place order; join policy
            // already decided which children are included.
            let results: Vec<Value> = inputs.iter().map(|(_, v)| v.clone()).collect();
            Ok(json!({ "results": results, "count": results.len() }))
        }
        "builtin.copy_artifact" => Err(HandlerFailure {
            error_class: "internal".into(),
            message: "builtin.copy_artifact is dispatched by the server".into(),
            retryable: false,
        }),
        "raxor.agent_task" => Err(HandlerFailure {
            error_class: "not_implemented".into(),
            message: "raxor.agent_task execution lands in the Pilot slice".into(),
            retryable: false,
        }),
        other => Err(HandlerFailure {
            error_class: "unknown_handler".into(),
            message: format!("handler {other} is not registered"),
            retryable: false,
        }),
    }
}

// ---------- validation (§6.2) ----------

fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 64
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

const SECRET_FIELD_NAMES: &[&str] = &[
    "password",
    "secret",
    "api_key",
    "apikey",
    "access_token",
    "credential",
    "private_key",
];

/// Secrets are references only: a secret-shaped field holding a plain
/// string anywhere in args/literals/defaults is a validation error.
fn scan_secret_plaintext(v: &Value, path: &str, errors: &mut Vec<TemplateError>) {
    match v {
        Value::Object(map) => {
            for (k, val) in map {
                let child = format!("{path}/{k}");
                if SECRET_FIELD_NAMES.contains(&k.to_lowercase().as_str()) && val.is_string() {
                    errors.push(TemplateError::new(
                        "secret_plaintext",
                        &child,
                        "secret values must be {\"secret_ref\": \"...\"} references, not plaintext",
                    ));
                }
                scan_secret_plaintext(val, &child, errors);
            }
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                scan_secret_plaintext(item, &format!("{path}/{i}"), errors);
            }
        }
        _ => {}
    }
}

pub fn is_secret_ref(v: &Value) -> bool {
    match v.as_object() {
        Some(map) => {
            map.len() == 1
                && map
                    .get("secret_ref")
                    .and_then(|r| r.as_str())
                    .map(|s| !s.is_empty() && s.len() <= 256)
                    .unwrap_or(false)
        }
        None => false,
    }
}

fn param_value_matches(param_type: ParamType, v: &Value) -> bool {
    match param_type {
        ParamType::String => v.as_str().map(|s| s.len() <= 8192).unwrap_or(false),
        ParamType::Number => v.as_f64().map(|n| n.is_finite()).unwrap_or(false),
        ParamType::Integer => v.as_i64().is_some() || v.as_u64().is_some(),
        ParamType::Boolean => v.is_boolean(),
        ParamType::Object => v.is_object(),
        ParamType::Array => v.is_array(),
        ParamType::SecretRef => is_secret_ref(v),
    }
}

/// Validate + normalize run parameters: unknown rejected, defaults
/// applied, required enforced, types checked (incl. secret refs).
pub fn validate_params(
    def: &TemplateDefinition,
    values: &Value,
) -> Result<Value, Vec<TemplateError>> {
    let mut errors = Vec::new();
    let Some(obj) = values.as_object() else {
        return Err(vec![TemplateError::new(
            "params_not_object",
            "/params",
            "parameters must be a JSON object",
        )]);
    };
    for key in obj.keys() {
        if !def.params.iter().any(|p| &p.name == key) {
            errors.push(TemplateError::new(
                "unknown_param",
                &format!("/params/{key}"),
                format!("parameter {key} is not declared"),
            ));
        }
    }
    let mut out = Map::new();
    for spec in &def.params {
        match obj.get(&spec.name).or(spec.default.as_ref()) {
            Some(v) => {
                if param_value_matches(spec.param_type, v) {
                    out.insert(spec.name.clone(), v.clone());
                } else {
                    errors.push(TemplateError::new(
                        "param_type",
                        &format!("/params/{}", spec.name),
                        format!("parameter {} does not match its declared type", spec.name),
                    ));
                }
            }
            None => {
                if spec.required {
                    errors.push(TemplateError::new(
                        "param_required",
                        &format!("/params/{}", spec.name),
                        format!("parameter {} is required", spec.name),
                    ));
                }
            }
        }
    }
    if errors.is_empty() {
        Ok(Value::Object(out))
    } else {
        Err(errors)
    }
}

fn validate_pointer_root(
    pointer: &str,
    def: &TemplateDefinition,
    input_places: &[String],
    path: &str,
    errors: &mut Vec<TemplateError>,
) {
    let Some(segments) = parse_pointer(pointer) else {
        errors.push(TemplateError::new(
            "invalid_pointer",
            path,
            format!("{pointer} is not an RFC 6901 JSON Pointer"),
        ));
        return;
    };
    match segments.first().map(|s| s.as_str()) {
        Some("params") => match segments.get(1) {
            Some(name) if def.params.iter().any(|p| &p.name == name) => {}
            _ => errors.push(TemplateError::new(
                "invalid_pointer",
                path,
                format!("{pointer} must reference a declared parameter"),
            )),
        },
        Some("tokens") => match segments.get(1) {
            Some(place) if input_places.iter().any(|p| p == place) => {}
            _ => errors.push(TemplateError::new(
                "invalid_pointer",
                path,
                format!("{pointer} must reference an input place of this transition"),
            )),
        },
        _ => errors.push(TemplateError::new(
            "invalid_pointer",
            path,
            format!("{pointer} must be rooted at /params/... or /tokens/<input-place>/..."),
        )),
    }
}

fn validate_guard(
    guard: &Guard,
    def: &TemplateDefinition,
    input_places: &[String],
    path: &str,
    depth: usize,
    nodes: &mut usize,
    errors: &mut Vec<TemplateError>,
) {
    *nodes += 1;
    if depth > MAX_GUARD_DEPTH || *nodes > MAX_GUARD_NODES {
        errors.push(TemplateError::new(
            "guard_too_large",
            path,
            "guard AST exceeds depth/node bounds",
        ));
        return;
    }
    let check_scalar = |v: &Value, errors: &mut Vec<TemplateError>| {
        if !is_scalar(v) {
            errors.push(TemplateError::new(
                "guard_value_not_scalar",
                path,
                "guard comparison values must be JSON scalars",
            ));
        }
        if let Some(s) = v.as_str() {
            if s.len() > MAX_GUARD_STRING {
                errors.push(TemplateError::new(
                    "guard_too_large",
                    path,
                    "guard string exceeds bound",
                ));
            }
        }
        if let Some(n) = v.as_f64() {
            if !n.is_finite() {
                errors.push(TemplateError::new(
                    "guard_value_not_finite",
                    path,
                    "guard numbers must be finite",
                ));
            }
        }
    };
    match guard {
        Guard::Always => {}
        Guard::Exists { path: p } => validate_pointer_root(p, def, input_places, path, errors),
        Guard::Eq { path: p, value } | Guard::Neq { path: p, value } => {
            validate_pointer_root(p, def, input_places, path, errors);
            check_scalar(value, errors);
        }
        Guard::In { path: p, values } => {
            validate_pointer_root(p, def, input_places, path, errors);
            if values.len() > MAX_GUARD_ARRAY {
                errors.push(TemplateError::new(
                    "guard_too_large",
                    path,
                    "guard `in` array exceeds bound",
                ));
            }
            for v in values {
                check_scalar(v, errors);
            }
        }
        Guard::Gt { path: p, value } | Guard::Lt { path: p, value } => {
            validate_pointer_root(p, def, input_places, path, errors);
            if !value.is_finite() {
                errors.push(TemplateError::new(
                    "guard_value_not_finite",
                    path,
                    "guard numbers must be finite",
                ));
            }
        }
        Guard::AllOf { args } | Guard::AnyOf { args } => {
            if args.len() > MAX_GUARD_ARRAY {
                errors.push(TemplateError::new(
                    "guard_too_large",
                    path,
                    "guard arg array exceeds bound",
                ));
            }
            for (i, g) in args.iter().enumerate() {
                validate_guard(
                    g,
                    def,
                    input_places,
                    &format!("{path}/args/{i}"),
                    depth + 1,
                    nodes,
                    errors,
                );
            }
        }
        Guard::Not { arg } => {
            validate_guard(arg, def, input_places, path, depth + 1, nodes, errors)
        }
    }
}

/// Full §6.2 deterministic validation. Collects all errors.
pub fn validate_template(def: &TemplateDefinition) -> Result<(), Vec<TemplateError>> {
    let mut errors = Vec::new();
    if def.schema_version != TEMPLATE_SCHEMA_VERSION {
        errors.push(TemplateError::new(
            "schema_version",
            "/schema_version",
            format!("schema_version must be {TEMPLATE_SCHEMA_VERSION}"),
        ));
    }
    if def.places.is_empty() || def.places.len() > MAX_PLACES {
        errors.push(TemplateError::new(
            "bounds",
            "/places",
            format!("places must number 1..={MAX_PLACES}"),
        ));
    }
    if def.transitions.is_empty() || def.transitions.len() > MAX_TRANSITIONS {
        errors.push(TemplateError::new(
            "bounds",
            "/transitions",
            format!("transitions must number 1..={MAX_TRANSITIONS}"),
        ));
    }
    if def.arcs.len() > MAX_ARCS {
        errors.push(TemplateError::new(
            "bounds",
            "/arcs",
            format!("arcs must number at most {MAX_ARCS}"),
        ));
    }
    if def.params.len() > MAX_PARAMS {
        errors.push(TemplateError::new(
            "bounds",
            "/params",
            format!("params must number at most {MAX_PARAMS}"),
        ));
    }
    if def.bounds.max_tokens == 0 || def.bounds.max_tokens > 10_000 {
        errors.push(TemplateError::new(
            "bounds",
            "/bounds/max_tokens",
            "max_tokens must be 1..=10000",
        ));
    }
    if def.bounds.max_dynamic_nodes > 256 {
        errors.push(TemplateError::new(
            "bounds",
            "/bounds/max_dynamic_nodes",
            "max_dynamic_nodes must be at most 256",
        ));
    }
    if def.bounds.max_depth > 8 {
        errors.push(TemplateError::new(
            "bounds",
            "/bounds/max_depth",
            "max_depth must be at most 8",
        ));
    }

    // Unique keys across the bipartite namespace.
    let mut seen: HashSet<&str> = HashSet::new();
    for (i, p) in def.places.iter().enumerate() {
        if !valid_key(&p.key) {
            errors.push(TemplateError::new(
                "invalid_key",
                &format!("/places/{i}/key"),
                "place key must be [A-Za-z0-9_-]{1,64}",
            ));
        }
        if !seen.insert(p.key.as_str()) {
            errors.push(TemplateError::new(
                "duplicate_key",
                &format!("/places/{i}/key"),
                format!("key {} is not unique", p.key),
            ));
        }
    }
    for (i, t) in def.transitions.iter().enumerate() {
        if !valid_key(&t.key) {
            errors.push(TemplateError::new(
                "invalid_key",
                &format!("/transitions/{i}/key"),
                "transition key must be [A-Za-z0-9_-]{1,64}",
            ));
        }
        if !seen.insert(t.key.as_str()) {
            errors.push(TemplateError::new(
                "duplicate_key",
                &format!("/transitions/{i}/key"),
                format!("key {} is not unique", t.key),
            ));
        }
    }
    let place_keys: HashSet<&str> = def.places.iter().map(|p| p.key.as_str()).collect();
    let transition_keys: HashSet<&str> = def.transitions.iter().map(|t| t.key.as_str()).collect();

    if def.start_places().is_empty() {
        errors.push(TemplateError::new(
            "no_start_place",
            "/places",
            "at least one start place is required",
        ));
    }
    if !def.places.iter().any(|p| p.is_end) {
        errors.push(TemplateError::new(
            "no_end_place",
            "/places",
            "at least one end place is required",
        ));
    }

    // Params.
    let mut param_names: HashSet<&str> = HashSet::new();
    for (i, p) in def.params.iter().enumerate() {
        if !valid_key(&p.name) || !param_names.insert(p.name.as_str()) {
            errors.push(TemplateError::new(
                "invalid_param",
                &format!("/params/{i}/name"),
                "param names must be unique [A-Za-z0-9_-]{1,64}",
            ));
        }
        if let Some(d) = &p.default {
            if !param_value_matches(p.param_type, d) {
                errors.push(TemplateError::new(
                    "param_default_type",
                    &format!("/params/{i}/default"),
                    "param default does not match its declared type",
                ));
            }
            scan_secret_plaintext(d, &format!("/params/{i}/default"), &mut errors);
        }
    }

    // Arcs: bipartite, known endpoints, no duplicates.
    let mut arc_seen: HashSet<(&str, &str, bool)> = HashSet::new();
    for (i, a) in def.arcs.iter().enumerate() {
        let path = format!("/arcs/{i}");
        let from_place = place_keys.contains(a.from.as_str());
        let from_transition = transition_keys.contains(a.from.as_str());
        let to_place = place_keys.contains(a.to.as_str());
        let to_transition = transition_keys.contains(a.to.as_str());
        if !from_place && !from_transition {
            errors.push(TemplateError::new(
                "unknown_arc_endpoint",
                &path,
                format!("arc from {} is not a place or transition", a.from),
            ));
        }
        if !to_place && !to_transition {
            errors.push(TemplateError::new(
                "unknown_arc_endpoint",
                &path,
                format!("arc to {} is not a place or transition", a.to),
            ));
        }
        if (from_place && to_place) || (from_transition && to_transition) {
            errors.push(TemplateError::new(
                "non_bipartite_arc",
                &path,
                "arcs must connect place->transition or transition->place",
            ));
        }
        if a.read && !(from_place && to_transition) {
            errors.push(TemplateError::new(
                "invalid_read_arc",
                &path,
                "read arcs must be place->transition",
            ));
        }
        if !arc_seen.insert((a.from.as_str(), a.to.as_str(), a.read)) {
            errors.push(TemplateError::new("duplicate_arc", &path, "duplicate arc"));
        }
    }

    // Reachability from start places; dead ends.
    let mut reachable: HashSet<String> = def.start_places().iter().map(|p| p.key.clone()).collect();
    loop {
        let mut grew = false;
        for a in &def.arcs {
            if reachable.contains(&a.from) && reachable.insert(a.to.clone()) {
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    for p in &def.places {
        if !reachable.contains(&p.key) {
            errors.push(TemplateError::new(
                "unreachable_place",
                "/places",
                format!("place {} is not reachable from a start place", p.key),
            ));
        }
        let has_in = def.arcs.iter().any(|a| a.to == p.key);
        let has_out = def.arcs.iter().any(|a| a.from == p.key);
        if p.is_start && has_in {
            errors.push(TemplateError::new(
                "start_has_input",
                "/places",
                format!("start place {} must have no incoming arcs", p.key),
            ));
        }
        if p.is_end && has_out {
            errors.push(TemplateError::new(
                "end_has_output",
                "/places",
                format!("end place {} must have no outgoing arcs", p.key),
            ));
        }
        if !p.is_start && !has_in {
            errors.push(TemplateError::new(
                "dead_place",
                "/places",
                format!("place {} has no incoming arcs", p.key),
            ));
        }
        if !p.is_end && !has_out {
            errors.push(TemplateError::new(
                "dead_end_place",
                "/places",
                format!("non-end place {} has no outgoing arcs", p.key),
            ));
        }
    }

    // Transitions: topology, handler, guard, mappings, join, retry.
    for (i, t) in def.transitions.iter().enumerate() {
        let path = format!("/transitions/{i}");
        if !reachable.contains(&t.key) {
            errors.push(TemplateError::new(
                "unreachable_transition",
                &path,
                format!("transition {} is not reachable", t.key),
            ));
        }
        let inputs = def.inputs_of(&t.key);
        let outputs = def.outputs_of(&t.key);
        if inputs.is_empty() {
            errors.push(TemplateError::new(
                "no_inputs",
                &path,
                "transition must have at least one consuming input place",
            ));
        }
        if outputs.is_empty() {
            errors.push(TemplateError::new(
                "no_outputs",
                &path,
                "transition must have at least one output place",
            ));
        }
        if lookup_handler(&t.handler_key, t.handler_schema_version).is_none() {
            errors.push(TemplateError::new(
                "unknown_handler",
                &format!("{path}/handler_key"),
                format!(
                    "handler {} schema_version {} is not registered",
                    t.handler_key, t.handler_schema_version
                ),
            ));
        }
        if !t.args.is_object() && !t.args.is_null() {
            errors.push(TemplateError::new(
                "args_not_object",
                &format!("{path}/args"),
                "handler args must be a JSON object",
            ));
        }
        scan_secret_plaintext(&t.args, &format!("{path}/args"), &mut errors);
        let mut guard_inputs = inputs.clone();
        guard_inputs.extend(def.read_inputs_of(&t.key));
        let mut nodes = 0usize;
        validate_guard(
            &t.guard,
            def,
            &guard_inputs,
            &format!("{path}/guard"),
            0,
            &mut nodes,
            &mut errors,
        );
        for (j, m) in t.output_mappings.iter().enumerate() {
            let mpath = format!("{path}/output_mappings/{j}");
            match (&m.from, &m.literal) {
                (Some(_), Some(_)) | (None, None) => errors.push(TemplateError::new(
                    "invalid_mapping",
                    &mpath,
                    "mapping needs exactly one of from/literal",
                )),
                (Some(from), None) => {
                    validate_pointer_root(from, def, &guard_inputs, &mpath, &mut errors)
                }
                (None, Some(lit)) => {
                    scan_secret_plaintext(lit, &mpath, &mut errors);
                    if lit.to_string().len() > 8192 {
                        errors.push(TemplateError::new(
                            "bounds",
                            &mpath,
                            "mapping literal too large",
                        ));
                    }
                }
            }
            if parse_pointer(&m.to).is_none() {
                errors.push(TemplateError::new(
                    "invalid_pointer",
                    &mpath,
                    "mapping `to` must be an RFC 6901 JSON Pointer",
                ));
            }
        }
        match &t.join {
            JoinPolicyV1::Quorum { min_count, .. } => {
                if *min_count < 1 || *min_count as usize > inputs.len().max(1) {
                    errors.push(TemplateError::new(
                        "invalid_join",
                        &format!("{path}/join"),
                        "quorum min_count must be 1..=declared child count",
                    ));
                }
            }
            JoinPolicyV1::BestEffort {
                deadline_ms: Some(d),
                ..
            } if *d == 0 || *d > 3_600_000 => {
                errors.push(TemplateError::new(
                    "invalid_join",
                    &format!("{path}/join"),
                    "best_effort deadline_ms must be 1..=3600000",
                ));
            }
            _ => {}
        }
        if t.retry.max_attempts < 1 || t.retry.max_attempts > MAX_ATTEMPTS {
            errors.push(TemplateError::new(
                "invalid_retry",
                &format!("{path}/retry"),
                format!("max_attempts must be 1..={MAX_ATTEMPTS}"),
            ));
        }
        if t.retry.backoff_ms > MAX_BACKOFF_MS {
            errors.push(TemplateError::new(
                "invalid_retry",
                &format!("{path}/retry"),
                format!("backoff_ms must be at most {MAX_BACKOFF_MS}"),
            ));
        }
        if let Some(d) = t.delay_ms {
            if d > MAX_DELAY_MS {
                errors.push(TemplateError::new(
                    "bounds",
                    &format!("{path}/delay_ms"),
                    format!("delay_ms must be at most {MAX_DELAY_MS}"),
                ));
            }
        }
        if let Some(ep) = &t.error_place {
            if !place_keys.contains(ep.as_str()) {
                errors.push(TemplateError::new(
                    "unknown_error_place",
                    &format!("{path}/error_place"),
                    format!("error_place {ep} is not a place"),
                ));
            }
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// Parse + size-bound + validate a template definition from JSON.
pub fn parse_template(value: &Value) -> Result<TemplateDefinition, Vec<TemplateError>> {
    if value.to_string().len() > MAX_TEMPLATE_BYTES {
        return Err(vec![TemplateError::new(
            "template_too_large",
            "/",
            format!("template exceeds {MAX_TEMPLATE_BYTES} bytes"),
        )]);
    }
    let def: TemplateDefinition = serde_json::from_value(value.clone()).map_err(|e| {
        vec![TemplateError::new(
            "template_schema",
            "/",
            format!("template does not match the typed schema: {e}"),
        )]
    })?;
    validate_template(&def)?;
    Ok(def)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn sample_def() -> TemplateDefinition {
        serde_json::from_value(json!({
            "schema_version": TEMPLATE_SCHEMA_VERSION,
            "params": [
                {"name": "name", "type": "string", "required": true},
                {"name": "count", "type": "integer", "default": 2},
                {"name": "api", "type": "secret_ref"}
            ],
            "places": [
                {"key": "start", "is_start": true},
                {"key": "checked"},
                {"key": "done", "is_end": true}
            ],
            "transitions": [
                {"key": "validate", "handler_key": "builtin.validate",
                 "args": {"required_pointers": ["/params/name"]}},
                {"key": "map", "handler_key": "builtin.map",
                 "guard": {"op": "gt", "path": "/params/count", "value": 0},
                 "output_mappings": [
                    {"to": "/greeting", "from": "/params/name"},
                    {"to": "/kind", "literal": "demo"}
                 ]}
            ],
            "arcs": [
                {"from": "start", "to": "validate"},
                {"from": "validate", "to": "checked"},
                {"from": "checked", "to": "map"},
                {"from": "map", "to": "done"}
            ]
        }))
        .unwrap()
    }

    #[test]
    fn valid_template_and_params() {
        let def = sample_def();
        validate_template(&def).unwrap();
        let params = validate_params(&def, &json!({"name": "li"})).unwrap();
        assert_eq!(params["count"], json!(2));
        assert!(validate_params(&def, &json!({})).is_err());
        assert!(validate_params(&def, &json!({"name": "x", "bogus": 1})).is_err());
        assert!(validate_params(&def, &json!({"name": "x", "count": "two"})).is_err());
        // Secret refs only.
        assert!(validate_params(
            &def,
            &json!({"name": "x", "api": {"secret_ref": "vault://k"}})
        )
        .is_ok());
        assert!(validate_params(&def, &json!({"name": "x", "api": "plaintext"})).is_err());
        // Hash is stable under key reordering of the source JSON.
        let reordered: Value = serde_json::from_str(
            &json!({"arcs": [], "places": [], "transitions": [],
                    "schema_version": TEMPLATE_SCHEMA_VERSION})
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            canonical_json(&reordered),
            canonical_json(&json!({"schema_version": TEMPLATE_SCHEMA_VERSION,
                "transitions": [], "places": [], "arcs": []}))
        );
        assert_eq!(template_content_hash(&def).len(), 64);
    }

    #[test]
    fn invalid_templates_rejected() {
        let mut def = sample_def();
        def.arcs.push(TemplateArc {
            from: "start".into(),
            to: "checked".into(),
            read: false,
        });
        let errs = validate_template(&def).unwrap_err();
        assert!(
            errs.iter().any(|e| e.code == "non_bipartite_arc"),
            "{errs:?}"
        );

        let mut def = sample_def();
        def.transitions[0].handler_key = "builtin.nope".into();
        assert!(validate_template(&def)
            .unwrap_err()
            .iter()
            .any(|e| e.code == "unknown_handler"));
        let mut def = sample_def();
        def.transitions[0].handler_schema_version = 99;
        assert!(validate_template(&def).is_err());

        let mut def = sample_def();
        def.transitions[1].guard = Guard::Eq {
            path: "/etc/passwd".into(),
            value: json!("x"),
        };
        assert!(validate_template(&def)
            .unwrap_err()
            .iter()
            .any(|e| e.code == "invalid_pointer"));

        let mut def = sample_def();
        def.transitions[0].args = json!({"api_key": "sk-plaintext"});
        assert!(validate_template(&def)
            .unwrap_err()
            .iter()
            .any(|e| e.code == "secret_plaintext"));

        let mut def = sample_def();
        def.transitions[1].join = JoinPolicyV1::Quorum {
            min_count: 5,
            cancel_remaining: false,
            on_quorum_unreachable: OnQuorumUnreachable::Fail,
        };
        assert!(validate_template(&def)
            .unwrap_err()
            .iter()
            .any(|e| e.code == "invalid_join"));
    }

    #[test]
    fn guard_ast_semantics() {
        let params = json!({"count": 3, "name": "li", "flag": true});
        let mut tokens = HashMap::new();
        tokens.insert("start".to_string(), json!({"nested": {"v": 1.0}}));
        let ctx = EvalContext {
            params: &params,
            tokens: &tokens,
        };
        assert!(eval_guard(&Guard::Always, &ctx));
        assert!(eval_guard(
            &Guard::Exists {
                path: "/params/name".into()
            },
            &ctx
        ));
        assert!(!eval_guard(
            &Guard::Exists {
                path: "/params/missing".into()
            },
            &ctx
        ));
        // int/float are both numbers; string "3" is a type mismatch.
        assert!(eval_guard(
            &Guard::Eq {
                path: "/tokens/start/nested/v".into(),
                value: json!(1)
            },
            &ctx
        ));
        assert!(!eval_guard(
            &Guard::Eq {
                path: "/params/count".into(),
                value: json!("3")
            },
            &ctx
        ));
        assert!(eval_guard(
            &Guard::In {
                path: "/params/name".into(),
                values: vec![json!("a"), json!("li")]
            },
            &ctx
        ));
        assert!(eval_guard(
            &Guard::Gt {
                path: "/params/count".into(),
                value: 2.5
            },
            &ctx
        ));
        assert!(!eval_guard(
            &Guard::Lt {
                path: "/params/name".into(),
                value: 2.5
            },
            &ctx
        ));
        assert!(eval_guard(
            &Guard::AllOf {
                args: vec![
                    Guard::Eq {
                        path: "/params/flag".into(),
                        value: json!(true)
                    },
                    Guard::Not {
                        arg: Box::new(Guard::Exists {
                            path: "/params/nope".into()
                        })
                    },
                ]
            },
            &ctx
        ));
        // Missing path: neq is false, not true.
        assert!(!eval_guard(
            &Guard::Neq {
                path: "/params/nope".into(),
                value: json!(1)
            },
            &ctx
        ));
    }

    fn outcome(id: &str, seq: i64, status: ChildStatus) -> ChildOutcome {
        ChildOutcome {
            task_id: id.into(),
            sequence: seq,
            status,
        }
    }

    #[test]
    fn join_semantics_all_any_quorum_best_effort() {
        let ok = |id: &str, seq: i64| outcome(id, seq, ChildStatus::Success(json!(id)));
        let bad = |id: &str, seq: i64| outcome(id, seq, ChildStatus::Failed);
        let run = |id: &str| outcome(id, 0, ChildStatus::Running);

        // all/fail, all/emit_partial (incl. empty)
        let all_fail = JoinPolicyV1::All {
            on_failure: OnFailure::Fail,
        };
        assert_eq!(
            evaluate_join(&all_fail, 2, &[ok("a", 1)], None),
            JoinDecision::Pending
        );
        assert!(matches!(
            evaluate_join(&all_fail, 2, &[ok("a", 1), bad("b", 2)], None),
            JoinDecision::Failed { .. }
        ));
        let all_partial = JoinPolicyV1::All {
            on_failure: OnFailure::EmitPartial,
        };
        assert_eq!(
            evaluate_join(&all_partial, 2, &[bad("b", 2), ok("a", 1)], None),
            JoinDecision::Complete {
                results: vec![json!("a")],
                cancel_remaining: false
            }
        );
        assert_eq!(
            evaluate_join(&all_partial, 1, &[bad("b", 2)], None),
            JoinDecision::Complete {
                results: vec![],
                cancel_remaining: false
            }
        );

        // any: first success by sequence wins; all failed policies.
        let any = JoinPolicyV1::Any {
            cancel_remaining: true,
            on_all_failed: OnAllFailed::EmitEmpty,
        };
        assert_eq!(
            evaluate_join(&any, 3, &[ok("b", 5), ok("a", 3), run("c")], None),
            JoinDecision::Complete {
                results: vec![json!("a")],
                cancel_remaining: true
            }
        );
        assert_eq!(
            evaluate_join(&any, 2, &[bad("a", 1), bad("b", 2)], None),
            JoinDecision::Complete {
                results: vec![],
                cancel_remaining: false
            }
        );

        // quorum: completes at min_count; unreachable policies.
        let quorum = JoinPolicyV1::Quorum {
            min_count: 2,
            cancel_remaining: false,
            on_quorum_unreachable: OnQuorumUnreachable::EmitPartial,
        };
        assert_eq!(
            evaluate_join(&quorum, 3, &[ok("a", 1), run("b"), run("c")], None),
            JoinDecision::Pending
        );
        assert_eq!(
            evaluate_join(&quorum, 3, &[ok("b", 2), ok("a", 1), run("c")], None),
            JoinDecision::Complete {
                results: vec![json!("a"), json!("b")],
                cancel_remaining: false
            }
        );
        assert_eq!(
            evaluate_join(&quorum, 3, &[ok("a", 1), bad("b", 2), bad("c", 3)], None),
            JoinDecision::Complete {
                results: vec![json!("a")],
                cancel_remaining: false
            }
        );

        // best_effort: all-terminal, deadline with/without success.
        let be = JoinPolicyV1::BestEffort {
            deadline_ms: Some(1000),
            cancel_remaining: true,
            on_all_failed: OnAllFailed::Fail,
            on_deadline_no_success: OnAllFailed::EmitEmpty,
        };
        assert_eq!(
            evaluate_join(&be, 2, &[ok("a", 1), run("b")], Some(500)),
            JoinDecision::Pending
        );
        assert_eq!(
            evaluate_join(&be, 2, &[ok("a", 1), run("b")], Some(1000)),
            JoinDecision::Complete {
                results: vec![json!("a")],
                cancel_remaining: true
            }
        );
        assert_eq!(
            evaluate_join(&be, 2, &[bad("a", 1), run("b")], Some(1000)),
            JoinDecision::Complete {
                results: vec![],
                cancel_remaining: true
            }
        );
        assert!(matches!(
            evaluate_join(&be, 2, &[bad("a", 1), bad("b", 2)], Some(10)),
            JoinDecision::Failed { .. }
        ));
        assert_eq!(
            evaluate_join(&be, 2, &[ok("b", 2), bad("a", 1)], Some(10)),
            JoinDecision::Complete {
                results: vec![json!("b")],
                cancel_remaining: false
            }
        );
    }

    #[test]
    fn builtin_handlers_and_registry() {
        let params = json!({"name": "li"});
        let mut tokens = HashMap::new();
        tokens.insert("start".to_string(), json!({"name": "li"}));
        let ctx = EvalContext {
            params: &params,
            tokens: &tokens,
        };
        let inputs = vec![("start".to_string(), json!({"name": "li"}))];
        let out = execute_builtin(
            "builtin.validate",
            &json!({"required_pointers": ["/params/name"],
                    "equals": [{"path": "/params/name", "value": "li"}]}),
            &inputs,
            &ctx,
        )
        .unwrap();
        assert_eq!(out["validated"], json!(true));
        let err = execute_builtin(
            "builtin.validate",
            &json!({"equals": [{"path": "/params/name", "value": "no"}]}),
            &inputs,
            &ctx,
        )
        .unwrap_err();
        assert_eq!(err.error_class, "validation");
        assert!(!err.retryable);

        let out = execute_builtin(
            "builtin.join",
            &json!({}),
            &[("a".into(), json!(1)), ("b".into(), json!(2))],
            &ctx,
        )
        .unwrap();
        assert_eq!(out, json!({"results": [1, 2], "count": 2}));

        // agent_task is registered but fails typed until Pilot.
        let spec = lookup_handler("raxor.agent_task", 1).unwrap();
        assert_eq!(spec.effect_class, EffectClass::ExternalNonIdempotent);
        let err = execute_builtin("raxor.agent_task", &json!({}), &inputs, &ctx).unwrap_err();
        assert_eq!(err.error_class, "not_implemented");
        for key in [
            "builtin.validate",
            "builtin.map",
            "builtin.join",
            "builtin.copy_artifact",
        ] {
            assert!(lookup_handler(key, 1).is_some(), "{key}");
        }

        // Mappings: copy + literal; missing source fails typed.
        let out = apply_mappings(
            &[
                Mapping {
                    to: "/greeting".into(),
                    from: Some("/params/name".into()),
                    literal: None,
                },
                Mapping {
                    to: "/kind".into(),
                    from: None,
                    literal: Some(json!("demo")),
                },
            ],
            &ctx,
            json!({}),
        )
        .unwrap();
        assert_eq!(out, json!({"greeting": "li", "kind": "demo"}));
        assert!(apply_mappings(
            &[Mapping {
                to: "/x".into(),
                from: Some("/params/missing".into()),
                literal: None
            }],
            &ctx,
            json!({}),
        )
        .is_err());
    }
}
