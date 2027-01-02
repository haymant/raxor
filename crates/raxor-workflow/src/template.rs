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

/// Declared resource request/limits for one transition
/// (WORKFLOW-ADR §10 R5). Requests are what admission checks
/// against live capacity; limits and the template hard limits
/// bound them. All fields optional: undeclared transitions keep
/// existing behavior.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ResourceSpec {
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
    #[serde(default)]
    pub priority: i32,
    /// queue | reject | require_user_decision when capacity or
    /// concurrency is insufficient.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_policy: Option<String>,
}

/// Template-level admission policy + hard limits (§11.3). Hard
/// limits are never overridden by estimates or manual override.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResourcePolicy {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hard_memory_limit_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hard_vram_limit_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrency: Option<u32>,
    #[serde(default = "default_true")]
    pub allow_queue: bool,
    #[serde(default = "default_true")]
    pub require_known_telemetry: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_providers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_models: Vec<String>,
}

fn default_true() -> bool {
    true
}

impl Default for ResourcePolicy {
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

/// Exact pin of a script handler from a git handler registry
/// (docs/HANDLER-REGISTRY.md). A published revision carrying a pin
/// always executes that registry entry (key + schema_version on the
/// transition, version/commit/source_hash here), never whatever a
/// later registry sync made current. Absent on builtin transitions
/// and on pre-registry templates (backward compatible).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandlerPin {
    /// Handler repo (registry) id that owns the entry.
    pub registry_id: String,
    /// Handler-declared version string from handler.toml.
    pub version: String,
    /// Git commit the entry was confirmed at.
    pub commit_sha: String,
    /// Hash of entry source + handler.toml (see script_handler).
    pub source_hash: String,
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
    /// Declared resources for admission (R5); absent = undeclared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<ResourceSpec>,
    /// Script-handler pin; required (and exact) for transitions
    /// whose handler comes from a git handler registry, forbidden
    /// on builtin handlers. The server auto-pins from the current
    /// registry at template save time when the author omits it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handler_pin: Option<HandlerPin>,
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
    /// Template admission policy + hard limits (R5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_policy: Option<ResourcePolicy>,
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
            // Read-only workspace file discovery, dispatched by the
            // server (needs the run's bound workspace/worktree root;
            // that binding is the authorization grant — no separate
            // capability grant is consulted). `directory` (relative
            // subpath, default ".") and `recursive` (default false)
            // come from transition args, else run params, else the
            // input token. Latest = greatest mtime, ties broken by
            // lexicographically smallest relative path. Escapes and
            // symlink escapes outside the root are rejected.
            handler_key: "builtin.latest_file".into(),
            schema_version: 1,
            input_schema: json!({"type":"object","properties":{
                "directory":{"type":"string","default":"."},
                "recursive":{"type":"boolean","default":false}}}),
            output_schema: json!({"type":"object","required":
                ["path","name","modified_at_ms","size"]}),
            effect_class: EffectClass::LocalIdempotent,
            supports_cancel: true,
            retryable_error_classes: vec![],
        },
        HandlerSpec {
            // Read-only first line of a workspace file, dispatched
            // by the server under the same workspace-binding grant
            // as builtin.latest_file. Path from args.path, else the
            // input token's `path` (builtin.latest_file output),
            // else params.path; must stay inside the root. The line
            // is capped (see server MAX_FIRST_LINE_CHARS).
            handler_key: "builtin.read_first_line".into(),
            schema_version: 1,
            input_schema: json!({"type":"object","properties":{
                "path":{"type":"string"}}}),
            output_schema: json!({"type":"object","required":
                ["path","first_line"]}),
            effect_class: EffectClass::LocalIdempotent,
            supports_cancel: true,
            retryable_error_classes: vec![],
        },
        HandlerSpec {
            // Pilot (§15.8-12): ACP agent task dispatched by the
            // server executor. Only failures the executor proves had
            // no external effect are retryable; unknown effects are
            // reconciled, never blindly replayed (§12).
            handler_key: "raxor.agent_task".into(),
            schema_version: 1,
            input_schema: obj.clone(),
            output_schema: obj.clone(),
            effect_class: EffectClass::ExternalNonIdempotent,
            supports_cancel: true,
            retryable_error_classes: vec![
                "agent_error".into(),
                "transport_closed_before_dispatch".into(),
            ],
        },
        HandlerSpec {
            // Wave 4: pinned-revision sub-workflow dispatch,
            // server-dispatched. Child may have external effects,
            // so conservatively external_non_idempotent; a child
            // failure is a typed subworkflow_failed, never retried
            // blindly.
            handler_key: "raxor.subworkflow".into(),
            schema_version: 1,
            input_schema: obj.clone(),
            output_schema: obj.clone(),
            effect_class: EffectClass::ExternalNonIdempotent,
            supports_cancel: true,
            retryable_error_classes: vec![],
        },
        HandlerSpec {
            // Wave 4 token lake: append-only typed token write,
            // server-dispatched, tier-guarded. Idempotent only in
            // the append sense (a retry appends a new token), so
            // local_idempotent is the honest class.
            handler_key: "raxor.lake_put".into(),
            schema_version: 1,
            input_schema: obj.clone(),
            output_schema: json!({"type":"object","required":["token_id","color"]}),
            effect_class: EffectClass::LocalIdempotent,
            supports_cancel: true,
            retryable_error_classes: vec![],
        },
        HandlerSpec {
            // Wave 4 token lake: point-in-time query
            // (known_at <= as_of), server-dispatched, pure.
            handler_key: "raxor.lake_query".into(),
            schema_version: 1,
            input_schema: obj.clone(),
            output_schema: json!({"type":"object","required":["tokens","count"]}),
            effect_class: EffectClass::Pure,
            supports_cancel: true,
            retryable_error_classes: vec![],
        },
        HandlerSpec {
            // HITL handoff (docs/HITL-HANDOFF.md): export a task
            // packet to an external agent, park in waiting_gate
            // until the owner accepts/rejects the imported
            // result. Server-dispatched; idempotent via the
            // workflow:{run}:{transition} handoff key, so a
            // retry/restart re-finds the same handoff and an
            // accepted result replays deterministically.
            handler_key: "raxor.hitl_handoff".into(),
            schema_version: 1,
            input_schema: obj.clone(),
            output_schema: json!({"type":"object","required":
                ["handoff_id","result","token_ids","packet_hash","result_hash"]}),
            effect_class: EffectClass::LocalIdempotent,
            supports_cancel: true,
            retryable_error_classes: vec!["handoff_timeout".into()],
        },
        HandlerSpec {
            // Wave R2: bounded concurrent subagent dispatch
            // (raxor-agent dispatcher over the ACP executor).
            // Children are external effects; unknown outcomes
            // reconcile, never blindly replay.
            handler_key: "raxor.subagent_dispatch".into(),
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

/// A handler known beyond the builtin registry: a script handler
/// from a git handler registry, with the pin metadata template
/// validation matches `handler_pin` against. `pin: None` describes
/// a handler that may be named but not pinned (not produced by the
/// server today; validation then rejects any pin on it).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RegisteredHandler {
    pub spec: HandlerSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<HandlerPin>,
    #[serde(default)]
    pub mutating: bool,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Declared workspace permission: "none" | "read" | "write".
    #[serde(default = "default_workspace_permission")]
    pub workspace_permission: String,
    #[serde(default)]
    pub network: bool,
}

fn default_workspace_permission() -> String {
    "none".into()
}

impl RegisteredHandler {
    /// Approval gate required before execution: mutating, workspace
    /// write, or external non-idempotent effect.
    pub fn requires_approval(&self) -> bool {
        self.mutating
            || self.workspace_permission == "write"
            || self.spec.effect_class == EffectClass::ExternalNonIdempotent
    }
}

/// Seeded example template definition (`latest-file-first-row`):
/// `builtin.latest_file` -> `builtin.read_first_line` over the run's
/// bound workspace/worktree root. Also the shape the conversation
/// conversion compiler emits for a "latest file, first row/line"
/// prompt. `directory_default`/`recursive_default` become the param
/// defaults; both params stay editable at run time.
pub fn latest_file_first_row_definition(
    directory_default: &str,
    recursive_default: bool,
) -> TemplateDefinition {
    let transition = |key: &str, label: &str, handler_key: &str| TemplateTransition {
        key: key.into(),
        label: Some(label.into()),
        handler_key: handler_key.into(),
        handler_schema_version: 1,
        args: json!({}),
        guard: Guard::Always,
        join: JoinPolicyV1::default(),
        // Read-only + idempotent: a bounded retry is safe.
        retry: RetrySpec {
            max_attempts: 2,
            backoff_ms: 0,
        },
        output_mappings: vec![],
        error_place: None,
        delay_ms: None,
        timeout_ms: None,
        resources: None,
        handler_pin: None,
    };
    TemplateDefinition {
        schema_version: TEMPLATE_SCHEMA_VERSION.into(),
        params: vec![
            ParamSpec {
                name: "directory".into(),
                param_type: ParamType::String,
                required: false,
                default: Some(json!(directory_default)),
                description: Some("Workspace-relative directory to search (default \".\")".into()),
            },
            ParamSpec {
                name: "recursive".into(),
                param_type: ParamType::Boolean,
                required: false,
                default: Some(json!(recursive_default)),
                description: Some(
                    "Descend into subdirectories (symlinked dirs are never followed)".into(),
                ),
            },
        ],
        places: vec![
            TemplatePlace {
                key: "start".into(),
                label: Some("Start".into()),
                is_start: true,
                is_end: false,
                color_set: None,
            },
            TemplatePlace {
                key: "latest_found".into(),
                label: Some("Latest file".into()),
                is_start: false,
                is_end: false,
                color_set: None,
            },
            TemplatePlace {
                key: "done".into(),
                label: Some("Done".into()),
                is_start: false,
                is_end: true,
                color_set: None,
            },
        ],
        transitions: vec![
            transition("latest_file", "Latest file", "builtin.latest_file"),
            transition(
                "read_first_line",
                "Read first line",
                "builtin.read_first_line",
            ),
        ],
        arcs: vec![
            TemplateArc {
                from: "start".into(),
                to: "latest_file".into(),
                read: false,
            },
            TemplateArc {
                from: "latest_file".into(),
                to: "latest_found".into(),
                read: false,
            },
            TemplateArc {
                from: "latest_found".into(),
                to: "read_first_line".into(),
                read: false,
            },
            TemplateArc {
                from: "read_first_line".into(),
                to: "done".into(),
                read: false,
            },
        ],
        bounds: TemplateBounds::default(),
        resource_policy: None,
    }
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
        "builtin.latest_file" | "builtin.read_first_line" => Err(HandlerFailure {
            error_class: "internal".into(),
            message: format!(
                "{handler_key} is dispatched by the server against the \
                 run's bound workspace/worktree root"
            ),
            retryable: false,
        }),
        "raxor.agent_task" => Err(HandlerFailure {
            error_class: "internal".into(),
            message: "raxor.agent_task is dispatched by the server ACP executor".into(),
            retryable: false,
        }),
        "raxor.subagent_dispatch" => Err(HandlerFailure {
            error_class: "internal".into(),
            message: "raxor.subagent_dispatch is dispatched by the server subagent dispatcher"
                .into(),
            retryable: false,
        }),
        "raxor.subworkflow" | "raxor.lake_put" | "raxor.lake_query" | "raxor.hitl_handoff" => {
            Err(HandlerFailure {
                error_class: "internal".into(),
                message: format!("{handler_key} is dispatched by the server"),
                retryable: false,
            })
        }
        other => Err(HandlerFailure {
            error_class: "unknown_handler".into(),
            message: format!("handler {other} is not registered"),
            retryable: false,
        }),
    }
}

// ---------- raxor.agent_task args + context policy (Pilot §7.3-7.4) ----------

pub const AGENT_CONTEXT_SCHEMA: &str = "raxor.agent_context.v1";
pub const EXPANSION_SCHEMA: &str = "raxor.workflow-expansion.v1";
pub const MAX_CONTEXT_BYTES: usize = 262_144;
pub const DEFAULT_CONTEXT_BYTES: usize = 32_768;

/// Explicit bounded context policy (§15.8): the agent receives exactly
/// the declared params/token fields (plus explicitly bounded history
/// when declared) — never an implied unseen transcript.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextPolicy {
    /// "none" | "all" | [param names]. Default "none": params are
    /// opt-in per field.
    #[serde(default)]
    pub include_params: Value,
    /// Token place keys to include. Default: the transition's
    /// consuming input places (resolved by the server).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_tokens: Option<Vec<String>>,
    #[serde(default = "default_context_bytes")]
    pub max_bytes: usize,
    /// {"mode":"none"} (default) or
    /// {"mode":"recent_messages","max_messages":N<=20}.
    #[serde(default)]
    pub history: Value,
}
fn default_context_bytes() -> usize {
    DEFAULT_CONTEXT_BYTES
}
impl Default for ContextPolicy {
    fn default() -> Self {
        Self {
            include_params: json!("none"),
            include_tokens: None,
            max_bytes: DEFAULT_CONTEXT_BYTES,
            history: json!({"mode": "none"}),
        }
    }
}
impl ContextPolicy {
    pub fn history_mode(&self) -> &str {
        self.history["mode"].as_str().unwrap_or("none")
    }
    pub fn history_max_messages(&self) -> usize {
        self.history["max_messages"].as_u64().unwrap_or(0) as usize
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentTaskArgs {
    pub profile_id: String,
    pub profile_revision: Option<i64>,
    pub instruction: String,
    pub context_policy: ContextPolicy,
    /// Planning transition: agent returns proposed child work that
    /// the server validates into a GraphExpanded overlay (§7.4).
    pub expand: bool,
    /// "branch" (default: denial routes via error_place / failure
    /// tokens) or "continue" (agent result stands despite denial).
    pub on_denial: String,
    /// Expansion depth injected by the overlay builder (0 = pinned).
    pub depth: u32,
    /// Wave R2 subagent profile (explore/plan/build/review or
    /// alias) whose tool allowlist/read-only boundary the server
    /// enforces as RAXOR policy input.
    pub subagent_profile: Option<String>,
    /// Explicit read-only override (wins over the profile default;
    /// `false` cannot widen a read-only profile — see server).
    pub read_only: Option<bool>,
    /// Caller tool allowlist, intersected with the profile's.
    pub tool_allowlist: Option<Vec<String>>,
    /// RSI task kind for metrics + Auto routing
    /// (extraction|script|review|code|research|media|…).
    pub task_kind: Option<String>,
    /// auto|acp|local — only consulted when profile_id="auto";
    /// an explicit profile always wins (manual selection).
    pub delegate_target: Option<String>,
    /// Goal this leaf rolls up to (metrics hierarchy).
    pub goal_id: Option<String>,
    /// Declared taxonomy dimensions (input size/language/quality)
    /// for Auto routing when instruction text alone understates
    /// the task (transcript in workspace, capped instruction).
    pub dimensions: Option<Value>,
}

pub fn parse_agent_args(args: &Value) -> Result<AgentTaskArgs, HandlerFailure> {
    let bad = |m: &str| HandlerFailure {
        error_class: "validation".into(),
        message: m.into(),
        retryable: false,
    };
    let obj = if args.is_null() {
        json!({})
    } else {
        args.clone()
    };
    if !obj.is_object() {
        return Err(bad("raxor.agent_task args must be an object"));
    }
    let context_policy: ContextPolicy = match obj.get("context_policy") {
        None | Some(Value::Null) => ContextPolicy::default(),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| bad(&format!("context_policy invalid: {e}")))?,
    };
    Ok(AgentTaskArgs {
        profile_id: obj["profile_id"].as_str().unwrap_or("default").to_string(),
        profile_revision: obj["profile_revision"].as_i64(),
        instruction: obj["instruction"].as_str().unwrap_or("").to_string(),
        context_policy,
        expand: obj["expand"].as_bool().unwrap_or(false),
        on_denial: obj["on_denial"].as_str().unwrap_or("branch").to_string(),
        depth: obj["_depth"].as_u64().unwrap_or(0) as u32,
        subagent_profile: obj["subagent_profile"].as_str().map(|s| s.to_string()),
        read_only: obj["read_only"].as_bool(),
        tool_allowlist: obj["tool_allowlist"].as_array().map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        }),
        task_kind: obj["task_kind"].as_str().map(|s| s.to_string()),
        delegate_target: obj["delegate_target"].as_str().map(|s| s.to_string()),
        goal_id: obj["goal_id"].as_str().map(|s| s.to_string()),
        dimensions: obj.get("dimensions").cloned().filter(|v| !v.is_null()),
    })
}

fn validate_agent_args(
    t: &TemplateTransition,
    def: &TemplateDefinition,
    path: &str,
    errors: &mut Vec<TemplateError>,
) {
    let args = if t.args.is_null() {
        json!({})
    } else {
        t.args.clone()
    };
    let Some(obj) = args.as_object() else {
        return; // args_not_object already reported
    };
    let allowed = [
        "profile_id",
        "profile_revision",
        "instruction",
        "context_policy",
        "expand",
        "on_denial",
        "subagent_profile",
        "read_only",
        "tool_allowlist",
        "task_kind",
        "delegate_target",
        "goal_id",
        "dimensions",
    ];
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            errors.push(TemplateError::new(
                "unknown_agent_arg",
                &format!("{path}/args/{key}"),
                format!("raxor.agent_task arg {key} is not declared"),
            ));
        }
    }
    if let Some(v) = obj.get("profile_id") {
        if v.as_str()
            .map(|s| s.is_empty() || s.len() > 128)
            .unwrap_or(true)
        {
            errors.push(TemplateError::new(
                "invalid_agent_arg",
                &format!("{path}/args/profile_id"),
                "profile_id must be a non-empty string",
            ));
        }
    }
    if let Some(v) = obj.get("delegate_target") {
        if !matches!(v.as_str(), Some("auto" | "acp" | "local")) {
            errors.push(TemplateError::new(
                "invalid_agent_arg",
                &format!("{path}/args/delegate_target"),
                "delegate_target must be auto|acp|local",
            ));
        }
    }
    if let Some(v) = obj.get("profile_revision") {
        if v.as_i64().map(|n| n < 1).unwrap_or(true) {
            errors.push(TemplateError::new(
                "invalid_agent_arg",
                &format!("{path}/args/profile_revision"),
                "profile_revision must be an integer >= 1",
            ));
        }
    }
    if let Some(v) = obj.get("instruction") {
        if v.as_str().map(|s| s.len() > 8192).unwrap_or(true) {
            errors.push(TemplateError::new(
                "invalid_agent_arg",
                &format!("{path}/args/instruction"),
                "instruction must be a string of at most 8192 bytes",
            ));
        }
    }
    // R2 policy args. Profile names mirror the raxor-agent
    // catalog (explore/plan/build/review + aliases).
    if let Some(v) = obj.get("subagent_profile") {
        const PROFILES: &[&str] = &[
            "explore", "scout", "explorer", "plan", "planner", "build", "executor", "worker",
            "review", "reviewer",
        ];
        if !v
            .as_str()
            .map(|s| PROFILES.contains(&s.to_ascii_lowercase().as_str()))
            .unwrap_or(false)
        {
            errors.push(TemplateError::new(
                "invalid_agent_arg",
                &format!("{path}/args/subagent_profile"),
                "subagent_profile must be explore|plan|build|review (or alias)",
            ));
        }
    }
    if let Some(v) = obj.get("read_only") {
        if !v.is_boolean() {
            errors.push(TemplateError::new(
                "invalid_agent_arg",
                &format!("{path}/args/read_only"),
                "read_only must be a boolean",
            ));
        }
    }
    if let Some(v) = obj.get("tool_allowlist") {
        let ok = v.as_array().map(|items| {
            items.len() <= 64
                && items.iter().all(|i| {
                    i.as_str()
                        .map(|s| !s.is_empty() && s.len() <= 64)
                        .unwrap_or(false)
                })
        }) == Some(true);
        if !ok {
            errors.push(TemplateError::new(
                "invalid_agent_arg",
                &format!("{path}/args/tool_allowlist"),
                "tool_allowlist must be an array of at most 64 tool names",
            ));
        }
    }
    if let Some(v) = obj.get("on_denial") {
        if !matches!(v.as_str(), Some("branch") | Some("continue")) {
            errors.push(TemplateError::new(
                "invalid_agent_arg",
                &format!("{path}/args/on_denial"),
                "on_denial must be \"branch\" or \"continue\"",
            ));
        }
    }
    if obj.get("expand").and_then(|v| v.as_bool()) == Some(true)
        && (def.bounds.max_dynamic_nodes == 0 || def.bounds.max_depth == 0)
    {
        errors.push(TemplateError::new(
            "expansion_unbounded",
            &format!("{path}/args/expand"),
            "expand requires bounds.max_dynamic_nodes > 0 and bounds.max_depth > 0",
        ));
    }
    if let Some(cp) = obj.get("context_policy") {
        let cpath = format!("{path}/args/context_policy");
        let parsed: Result<ContextPolicy, _> = serde_json::from_value(cp.clone());
        match parsed {
            Err(e) => errors.push(TemplateError::new(
                "invalid_context_policy",
                &cpath,
                format!("context_policy invalid: {e}"),
            )),
            Ok(policy) => {
                match &policy.include_params {
                    Value::String(s) if s == "none" || s == "all" => {}
                    Value::Array(names) => {
                        for n in names {
                            let ok = n
                                .as_str()
                                .map(|name| def.params.iter().any(|p| p.name == name))
                                .unwrap_or(false);
                            if !ok {
                                errors.push(TemplateError::new(
                                    "invalid_context_policy",
                                    &format!("{cpath}/include_params"),
                                    format!("include_params entry {n} is not a declared parameter"),
                                ));
                            }
                        }
                    }
                    _ => errors.push(TemplateError::new(
                        "invalid_context_policy",
                        &format!("{cpath}/include_params"),
                        "include_params must be \"none\", \"all\", or an array of parameter names",
                    )),
                }
                if let Some(places) = &policy.include_tokens {
                    for place in places {
                        if def.place(place).is_none() {
                            errors.push(TemplateError::new(
                                "invalid_context_policy",
                                &format!("{cpath}/include_tokens"),
                                format!("include_tokens place {place} is not declared"),
                            ));
                        }
                    }
                }
                if policy.max_bytes < 256 || policy.max_bytes > MAX_CONTEXT_BYTES {
                    errors.push(TemplateError::new(
                        "invalid_context_policy",
                        &format!("{cpath}/max_bytes"),
                        format!("max_bytes must be 256..={MAX_CONTEXT_BYTES}"),
                    ));
                }
                match policy.history_mode() {
                    "none" => {}
                    "recent_messages" => {
                        let n = policy.history_max_messages();
                        if n == 0 || n > 20 {
                            errors.push(TemplateError::new(
                                "invalid_context_policy",
                                &format!("{cpath}/history"),
                                "recent_messages max_messages must be 1..=20",
                            ));
                        }
                    }
                    other => errors.push(TemplateError::new(
                        "invalid_context_policy",
                        &format!("{cpath}/history"),
                        format!("history mode {other} is not supported (none|recent_messages)"),
                    )),
                }
            }
        }
    }
}

/// Build the exact bounded package transmitted to the agent (§15.8).
/// `params`/`tokens` are already policy-selected by the caller;
/// `history` is empty unless the policy declared bounded history.
/// Fails typed when the package exceeds the declared byte bound —
/// context is never silently truncated or silently widened.
#[allow(clippy::too_many_arguments)]
/// Wave R2 `raxor.subagent_dispatch` args: bounded children, each
/// an agent-task-shaped spec with a subagent profile; explicit
/// join policy and concurrency/depth/count bounds. The server
/// dispatcher enforces the same bounds again at runtime.
fn validate_subagent_args(
    t: &TemplateTransition,
    def: &TemplateDefinition,
    path: &str,
    errors: &mut Vec<TemplateError>,
) {
    let args = if t.args.is_null() {
        json!({})
    } else {
        t.args.clone()
    };
    let Some(obj) = args.as_object() else {
        return;
    };
    let allowed = [
        "children",
        "join_policy",
        "max_concurrent",
        "max_depth",
        "max_children",
        "profile_id",
        "profile_revision",
        "context_policy",
    ];
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            errors.push(TemplateError::new(
                "unknown_subagent_arg",
                &format!("{path}/args/{key}"),
                format!("raxor.subagent_dispatch arg {key} is not declared"),
            ));
        }
    }
    if let Some(v) = obj.get("join_policy") {
        if !matches!(
            v.as_str(),
            Some("all_or_nothing") | Some("collect_all") | Some("first_success")
        ) {
            errors.push(TemplateError::new(
                "invalid_subagent_arg",
                &format!("{path}/args/join_policy"),
                "join_policy must be all_or_nothing|collect_all|first_success",
            ));
        }
    }
    for (key, max) in [
        ("max_concurrent", 8u64),
        ("max_depth", 4),
        ("max_children", 16),
    ] {
        if let Some(v) = obj.get(key) {
            if v.as_u64().map(|n| n == 0 || n > max).unwrap_or(true) {
                errors.push(TemplateError::new(
                    "invalid_subagent_arg",
                    &format!("{path}/args/{key}"),
                    format!("{key} must be an integer 1..={max}"),
                ));
            }
        }
    }
    let max_children = obj
        .get("max_children")
        .and_then(|v| v.as_u64())
        .unwrap_or(4) as usize;
    match obj.get("children").and_then(|v| v.as_array()) {
        None => errors.push(TemplateError::new(
            "invalid_subagent_arg",
            &format!("{path}/args/children"),
            "children must be a non-empty array of child specs",
        )),
        Some(children) => {
            if children.is_empty() || children.len() > 16 {
                errors.push(TemplateError::new(
                    "invalid_subagent_arg",
                    &format!("{path}/args/children"),
                    "children must contain 1..=16 child specs",
                ));
            }
            if children.len() > max_children {
                errors.push(TemplateError::new(
                    "invalid_subagent_arg",
                    &format!("{path}/args/children"),
                    format!(
                        "children count {} exceeds max_children {max_children}",
                        children.len()
                    ),
                ));
            }
            for (i, child) in children.iter().enumerate() {
                let cpath = format!("{path}/args/children/{i}");
                let Some(child_obj) = child.as_object() else {
                    errors.push(TemplateError::new(
                        "invalid_subagent_arg",
                        &cpath,
                        "child spec must be an object",
                    ));
                    continue;
                };
                let child_allowed = [
                    "key",
                    "profile_id",
                    "profile_revision",
                    "instruction",
                    "subagent_profile",
                    "read_only",
                    "tool_allowlist",
                    "context_policy",
                    "timeout_ms",
                ];
                for key in child_obj.keys() {
                    if !child_allowed.contains(&key.as_str()) {
                        errors.push(TemplateError::new(
                            "unknown_subagent_arg",
                            &format!("{cpath}/{key}"),
                            format!("subagent child arg {key} is not declared"),
                        ));
                    }
                }
                if child_obj
                    .get("instruction")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().is_empty() || s.len() > 8192)
                    .unwrap_or(true)
                {
                    errors.push(TemplateError::new(
                        "invalid_subagent_arg",
                        &format!("{cpath}/instruction"),
                        "child instruction is required (at most 8192 bytes)",
                    ));
                }
                // Reuse agent-arg validation (profile names,
                // allowlist shape, context policy) on a synthetic
                // agent_task transition carrying the child args.
                let mut synthetic_args = child.clone();
                if let Some(map) = synthetic_args.as_object_mut() {
                    map.remove("key");
                    map.remove("timeout_ms");
                }
                let synthetic: TemplateTransition = serde_json::from_value(json!({
                    "key": format!("child-{i}"),
                    "handler_key": "raxor.agent_task",
                    "args": synthetic_args,
                }))
                .unwrap();
                validate_agent_args(&synthetic, def, &cpath, errors);
                if let Some(v) = child_obj.get("timeout_ms") {
                    if v.as_u64().map(|n| n == 0 || n > 3_600_000).unwrap_or(true) {
                        errors.push(TemplateError::new(
                            "invalid_subagent_arg",
                            &format!("{cpath}/timeout_ms"),
                            "child timeout_ms must be 1..=3600000",
                        ));
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)] // pinned context-package fields; grouping would obscure call sites
pub fn build_context_package(
    workflow_run_id: &str,
    transition_key: &str,
    attempt: i64,
    instruction: &str,
    policy: &ContextPolicy,
    selected_params: Value,
    selected_tokens: Value,
    history: Vec<Value>,
) -> Result<(Value, String), HandlerFailure> {
    // Secret references are never transmitted, even when a token
    // payload carried the params object upstream: the reference
    // name itself is redacted in the package.
    fn scrub_secret_refs(v: &Value) -> Value {
        match v {
            Value::Object(map) => {
                if is_secret_ref(v) {
                    return json!({"secret_ref": "[redacted]"});
                }
                Value::Object(
                    map.iter()
                        .map(|(k, val)| (k.clone(), scrub_secret_refs(val)))
                        .collect(),
                )
            }
            Value::Array(items) => Value::Array(items.iter().map(scrub_secret_refs).collect()),
            other => other.clone(),
        }
    }
    let package = json!({
        "schema_version": AGENT_CONTEXT_SCHEMA,
        "workflow_run_id": workflow_run_id,
        "transition_key": transition_key,
        "attempt": attempt,
        "instruction": instruction,
        "params": scrub_secret_refs(&selected_params),
        "tokens": scrub_secret_refs(&selected_tokens),
        "context_policy": serde_json::to_value(policy).unwrap_or(json!({})),
        "history": scrub_secret_refs(&Value::Array(history)),
        "note": "Only the fields in this package were transmitted. \
                 No other conversation transcript, tool internals, or \
                 hidden agent state is included unless listed under \
                 history per the declared context_policy.",
    });
    let bytes = canonical_json(&package).len();
    if bytes > policy.max_bytes {
        return Err(HandlerFailure {
            error_class: "context_too_large".into(),
            message: format!(
                "context package is {bytes} bytes, exceeding declared max_bytes {}",
                policy.max_bytes
            ),
            retryable: false,
        });
    }
    let hash = sha256_hex(canonical_json(&package).as_bytes());
    Ok((package, hash))
}

/// Select policy-declared params. Secret references stay references.
pub fn select_params(policy: &ContextPolicy, params: &Value) -> Value {
    match &policy.include_params {
        Value::String(s) if s == "all" => params.clone(),
        Value::Array(names) => {
            let mut out = Map::new();
            for n in names.iter().filter_map(|n| n.as_str()) {
                if let Some(v) = params.get(n) {
                    out.insert(n.to_string(), v.clone());
                }
            }
            Value::Object(out)
        }
        _ => json!({}),
    }
}

// ---------- dynamic expansion overlays (§7.2/§7.4) ----------

/// Parse proposed child work from agent output text: a ```json fence
/// or a bare JSON object carrying {"children":[...]}. The result is
/// data for validation, never an instruction to bypass the scheduler.
pub fn parse_child_work(text: &str) -> Result<Vec<Value>, String> {
    let mut candidates: Vec<String> = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("```") {
        let after = &rest[start + 3..];
        let after = after.strip_prefix("json").unwrap_or(after);
        match after.find("```") {
            Some(end) => {
                candidates.push(after[..end].trim().to_string());
                rest = &after[end + 3..];
            }
            None => break,
        }
    }
    if let (Some(a), Some(b)) = (text.find('{'), text.rfind('}')) {
        if b > a {
            candidates.push(text[a..=b].to_string());
        }
    }
    for cand in candidates {
        if let Ok(v) = serde_json::from_str::<Value>(&cand) {
            if let Some(children) = v["children"].as_array() {
                return Ok(children.clone());
            }
            if let Some(children) = v.as_array() {
                return Ok(children.clone());
            }
        }
    }
    Err("agent output contains no {\"children\":[...]} child-work proposal".into())
}

/// Validate proposed child work against template bounds and build the
/// durable overlay (added places/transitions/arcs + child input
/// payloads). The pinned revision is never mutated; runtime lookup
/// is pinned ∪ overlays in event order (§7.2).
#[allow(clippy::too_many_arguments)]
pub fn build_expansion_overlay(
    def: &TemplateDefinition,
    parent_transition_key: &str,
    parent_outputs: &[String],
    expansion_id: &str,
    children: &[Value],
    existing_dynamic_nodes: usize,
    parent_depth: u32,
    parent_output: &Value,
) -> Result<Value, Vec<TemplateError>> {
    build_expansion_overlay_with_handlers(
        def,
        parent_transition_key,
        parent_outputs,
        expansion_id,
        children,
        existing_dynamic_nodes,
        parent_depth,
        parent_output,
        &[],
    )
}

/// Expansion overlay with script-handler children: a child naming a
/// handler in `extra` (the owner's current registry entries) is
/// pinned to that entry in the durable overlay — an explicit child
/// `handler_pin` must match it exactly, an omitted pin is filled
/// from the current entry (the proposing agent cannot know hashes;
/// the pin is recorded before execution, so later syncs do not
/// change what the child runs). Ambiguous keys (same key+schema in
/// two registries, no explicit pin) are rejected.
#[allow(clippy::too_many_arguments)]
pub fn build_expansion_overlay_with_handlers(
    def: &TemplateDefinition,
    parent_transition_key: &str,
    parent_outputs: &[String],
    expansion_id: &str,
    children: &[Value],
    existing_dynamic_nodes: usize,
    parent_depth: u32,
    parent_output: &Value,
    extra: &[RegisteredHandler],
) -> Result<Value, Vec<TemplateError>> {
    let mut errors = Vec::new();
    let depth = parent_depth + 1;
    if depth > def.bounds.max_depth {
        errors.push(TemplateError::new(
            "expansion_depth",
            "/children",
            format!(
                "expansion depth {depth} exceeds bounds.max_depth {}",
                def.bounds.max_depth
            ),
        ));
    }
    if children.is_empty() {
        errors.push(TemplateError::new(
            "expansion_empty",
            "/children",
            "child work proposal must contain at least one child",
        ));
    }
    // Nodes added: per child an in-place, out-place, transition; plus
    // one join transition.
    let added_nodes = children.len() * 3 + 1;
    if existing_dynamic_nodes + added_nodes > def.bounds.max_dynamic_nodes as usize {
        errors.push(TemplateError::new(
            "expansion_bounds",
            "/children",
            format!(
                "expansion adds {added_nodes} nodes; {existing_dynamic_nodes} existing + \
                 {added_nodes} exceeds bounds.max_dynamic_nodes {}",
                def.bounds.max_dynamic_nodes
            ),
        ));
    }
    if parent_outputs.is_empty() {
        errors.push(TemplateError::new(
            "expansion_no_output",
            "/children",
            "planning transition has no output place to join into",
        ));
    }
    let prefix = format!("exp-{expansion_id}");
    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut places: Vec<Value> = Vec::new();
    let mut transitions: Vec<Value> = Vec::new();
    let mut arcs: Vec<Value> = Vec::new();
    let mut child_inputs: Vec<Value> = Vec::new();
    for (i, child) in children.iter().enumerate() {
        let cpath = format!("/children/{i}");
        let key = child["key"].as_str().unwrap_or("");
        if !valid_key(key) || !seen_keys.insert(key.to_string()) {
            errors.push(TemplateError::new(
                "expansion_child_key",
                &cpath,
                format!("child key {key:?} is invalid or duplicated"),
            ));
            continue;
        }
        let handler_key = child["handler_key"].as_str().unwrap_or("");
        let schema_version = child["handler_schema_version"].as_u64().unwrap_or(1) as u32;
        let builtin = lookup_handler(handler_key, schema_version);
        let script_matches: Vec<&RegisteredHandler> = extra
            .iter()
            .filter(|h| {
                h.spec.handler_key == handler_key && h.spec.schema_version == schema_version
            })
            .collect();
        if builtin.is_none() && script_matches.is_empty() {
            errors.push(TemplateError::new(
                "expansion_handler",
                &cpath,
                format!("child handler {handler_key} v{schema_version} is not registered"),
            ));
            continue;
        }
        // Resolve the script pin for this child (see fn docs).
        let mut child_pin: Option<HandlerPin> = None;
        if builtin.is_some() {
            if !child["handler_pin"].is_null() {
                errors.push(TemplateError::new(
                    "handler_pin_on_builtin",
                    &cpath,
                    format!("builtin child handler {handler_key} must not carry a handler_pin"),
                ));
                continue;
            }
        } else {
            let explicit: Option<HandlerPin> = if child["handler_pin"].is_null() {
                None
            } else {
                match serde_json::from_value(child["handler_pin"].clone()) {
                    Ok(pin) => Some(pin),
                    Err(e) => {
                        errors.push(TemplateError::new(
                            "handler_pin_mismatch",
                            &cpath,
                            format!("child handler_pin is malformed: {e}"),
                        ));
                        continue;
                    }
                }
            };
            match explicit {
                Some(pin) => {
                    if script_matches.iter().any(|h| h.pin.as_ref() == Some(&pin)) {
                        child_pin = Some(pin);
                    } else {
                        errors.push(TemplateError::new(
                            "handler_pin_mismatch",
                            &cpath,
                            format!(
                                "child handler_pin for {handler_key} does not match a current registry entry"
                            ),
                        ));
                        continue;
                    }
                }
                None => {
                    let pins: Vec<&HandlerPin> = script_matches
                        .iter()
                        .filter_map(|h| h.pin.as_ref())
                        .collect();
                    if pins.len() == 1 {
                        child_pin = Some(pins[0].clone());
                    } else {
                        errors.push(TemplateError::new(
                            "handler_pin_required",
                            &cpath,
                            format!(
                                "child script handler {handler_key} is ambiguous across registries; an explicit handler_pin is required"
                            ),
                        ));
                        continue;
                    }
                }
            }
        }
        let mut child_args = if child["args"].is_null() {
            json!({})
        } else {
            child["args"].clone()
        };
        if !child_args.is_object() {
            errors.push(TemplateError::new(
                "expansion_child_args",
                &cpath,
                "child args must be an object",
            ));
            continue;
        }
        scan_secret_plaintext(&child_args, &cpath, &mut errors);
        if handler_key == "raxor.agent_task" {
            // Nested planning is bounded by the same depth rule.
            if child_args["expand"].as_bool() == Some(true) && depth >= def.bounds.max_depth {
                errors.push(TemplateError::new(
                    "expansion_depth",
                    &cpath,
                    "nested expand would exceed bounds.max_depth",
                ));
            }
            if let Some(obj) = child_args.as_object_mut() {
                obj.insert("_depth".into(), json!(depth));
            }
            // Reuse template arg validation on a synthetic transition.
            let synthetic: TemplateTransition = serde_json::from_value(json!({
                "key": key, "handler_key": handler_key, "args": child_args,
            }))
            .unwrap();
            let mut arg_errors = Vec::new();
            validate_agent_args(&synthetic, def, &cpath, &mut arg_errors);
            // _depth is server-injected, not an author error.
            arg_errors.retain(|e| !e.path.ends_with("/_depth"));
            errors.extend(arg_errors);
        }
        let timeout_ms = child["timeout_ms"].as_u64();
        if timeout_ms.map(|t| t == 0 || t > 3_600_000).unwrap_or(false) {
            errors.push(TemplateError::new(
                "expansion_bounds",
                &cpath,
                "child timeout_ms must be 1..=3600000",
            ));
        }
        let in_place = format!("{prefix}-in-{key}");
        let out_place = format!("{prefix}-out-{key}");
        let transition_key = format!("{prefix}-{key}");
        places.push(json!({"key": in_place, "label": format!("{key} input")}));
        places.push(json!({"key": out_place, "label": format!("{key} output")}));
        let mut transition = json!({
            "key": transition_key,
            "label": child["label"].as_str().unwrap_or(key),
            "handler_key": handler_key,
            "handler_schema_version": schema_version,
            "args": child_args,
            "join": {"kind": "all", "on_failure": "fail"},
            "retry": child.get("retry").cloned().unwrap_or(json!({"max_attempts": 1})),
        });
        if let Some(t) = timeout_ms {
            transition["timeout_ms"] = json!(t);
        }
        if let Some(pin) = &child_pin {
            transition["handler_pin"] = serde_json::to_value(pin).unwrap_or(Value::Null);
        }
        if let Some(ep) = child["error_place"].as_str() {
            if def.place(ep).is_some() {
                transition["error_place"] = json!(ep);
            } else {
                errors.push(TemplateError::new(
                    "expansion_child_args",
                    &cpath,
                    format!("child error_place {ep} is not a declared place"),
                ));
            }
        }
        transitions.push(transition);
        arcs.push(json!({"from": in_place, "to": transition_key}));
        arcs.push(json!({"from": transition_key, "to": out_place}));
        arcs.push(json!({"from": out_place, "to": format!("{prefix}-join")}));
        let input = if child["input"].is_null() {
            json!({})
        } else {
            child["input"].clone()
        };
        child_inputs.push(json!({
            "place": in_place,
            "child_key": key,
            "payload": {
                "child_key": key,
                "input": input,
                "parent_transition_key": parent_transition_key,
                "parent_output": parent_output,
            },
        }));
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    transitions.push(json!({
        "key": format!("{prefix}-join"),
        "label": "expansion join",
        "handler_key": "builtin.join",
        "handler_schema_version": 1,
        "args": {},
        "join": {"kind": "all", "on_failure": "fail"},
        "retry": {"max_attempts": 1},
    }));
    for out in parent_outputs {
        arcs.push(json!({"from": format!("{prefix}-join"), "to": out}));
    }
    Ok(json!({
        "schema_version": EXPANSION_SCHEMA,
        "expansion_id": expansion_id,
        "parent_transition_key": parent_transition_key,
        "depth": depth,
        "added_nodes": added_nodes,
        "places": places,
        "transitions": transitions,
        "arcs": arcs,
        "child_inputs": child_inputs,
        "children": children,
    }))
}

/// Runtime graph = pinned revision ∪ accepted overlays in event
/// order. Replay reconstructs the same graph without the agent.
pub fn merge_definition(base: &TemplateDefinition, overlays: &[Value]) -> TemplateDefinition {
    let mut def = base.clone();
    for overlay in overlays {
        if let Ok(places) = serde_json::from_value::<Vec<TemplatePlace>>(overlay["places"].clone())
        {
            for place in places {
                if def.place(&place.key).is_none() {
                    def.places.push(place);
                }
            }
        }
        if let Ok(transitions) =
            serde_json::from_value::<Vec<TemplateTransition>>(overlay["transitions"].clone())
        {
            for transition in transitions {
                if def.transition(&transition.key).is_none() {
                    def.transitions.push(transition);
                }
            }
        }
        if let Ok(arcs) = serde_json::from_value::<Vec<TemplateArc>>(overlay["arcs"].clone()) {
            for arc in arcs {
                if !def
                    .arcs
                    .iter()
                    .any(|a| a.from == arc.from && a.to == arc.to && a.read == arc.read)
                {
                    def.arcs.push(arc);
                }
            }
        }
    }
    def
}

// ---------- restart reconciliation classification (§12) ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconciliationClass {
    /// No external effect was dispatched (or the handler is
    /// pure/local-idempotent): release the claim for a new attempt.
    SafelyRetryable,
    /// Provider result is already persisted: harvest it, never
    /// re-invoke the agent.
    Queryable,
    /// A durable gate is pending: wait for the user.
    WaitingForUser,
    /// Effect may have happened and cannot be queried: human
    /// reconciliation required, no blind replay.
    Unknown,
}

impl ReconciliationClass {
    pub fn as_str(&self) -> &'static str {
        match self {
            ReconciliationClass::SafelyRetryable => "safely_retryable",
            ReconciliationClass::Queryable => "queryable",
            ReconciliationClass::WaitingForUser => "waiting_for_user",
            ReconciliationClass::Unknown => "unknown",
        }
    }
}

pub fn classify_reconciliation(
    handler_key: &str,
    prompt_dispatched: bool,
    provider_completed_with_output: bool,
    gate_pending: bool,
) -> ReconciliationClass {
    if gate_pending {
        return ReconciliationClass::WaitingForUser;
    }
    if provider_completed_with_output {
        return ReconciliationClass::Queryable;
    }
    if handler_key != "raxor.agent_task" && handler_key != "raxor.subagent_dispatch" {
        // Deterministic handlers are pure or local-idempotent
        // (copy_artifact uses a deterministic copy id).
        return ReconciliationClass::SafelyRetryable;
    }
    if !prompt_dispatched {
        return ReconciliationClass::SafelyRetryable;
    }
    ReconciliationClass::Unknown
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

/// Full §6.2 deterministic validation against the builtin handler
/// registry only. Collects all errors.
pub fn validate_template(def: &TemplateDefinition) -> Result<(), Vec<TemplateError>> {
    validate_template_impl(def, &[], true)
}

/// Validation against builtin + extra (script) handlers. Strict on
/// pins: a script-handler transition must carry a `handler_pin`
/// exactly matching one of `extra` (registry_id, version,
/// commit_sha, source_hash, plus key + schema_version), and a
/// builtin transition must not carry a pin. The server supplies
/// current registry entries at authoring time (after auto-pinning)
/// and all stored entries (current + historical) at run creation,
/// so a published revision keeps running its pinned source after
/// later syncs or repo archival.
pub fn validate_template_with_handlers(
    def: &TemplateDefinition,
    extra: &[RegisteredHandler],
) -> Result<(), Vec<TemplateError>> {
    validate_template_impl(def, extra, true)
}

fn validate_template_impl(
    def: &TemplateDefinition,
    extra: &[RegisteredHandler],
    require_pin: bool,
) -> Result<(), Vec<TemplateError>> {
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
        // Declared failure routing is a real edge for reachability:
        // a denial/error branch place is reachable via its transition.
        for t in &def.transitions {
            if reachable.contains(&t.key) {
                if let Some(ep) = &t.error_place {
                    if reachable.insert(ep.clone()) {
                        grew = true;
                    }
                }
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
        let has_in = def.arcs.iter().any(|a| a.to == p.key)
            || def
                .transitions
                .iter()
                .any(|t| t.error_place.as_deref() == Some(p.key.as_str()));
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
        let builtin = lookup_handler(&t.handler_key, t.handler_schema_version);
        let script_matches: Vec<&RegisteredHandler> = extra
            .iter()
            .filter(|h| {
                h.spec.handler_key == t.handler_key
                    && h.spec.schema_version == t.handler_schema_version
            })
            .collect();
        if builtin.is_none() && script_matches.is_empty() {
            errors.push(TemplateError::new(
                "unknown_handler",
                &format!("{path}/handler_key"),
                format!(
                    "handler {} schema_version {} is not registered",
                    t.handler_key, t.handler_schema_version
                ),
            ));
        }
        if builtin.is_some() && t.handler_pin.is_some() {
            errors.push(TemplateError::new(
                "handler_pin_on_builtin",
                &format!("{path}/handler_pin"),
                format!(
                    "builtin handler {} must not carry a handler_pin",
                    t.handler_key
                ),
            ));
        }
        if builtin.is_none() && !script_matches.is_empty() {
            match &t.handler_pin {
                None => {
                    if require_pin {
                        errors.push(TemplateError::new(
                            "handler_pin_required",
                            &format!("{path}/handler_pin"),
                            format!(
                                "script handler {} must carry a handler_pin                                  matching a stored registry entry",
                                t.handler_key
                            ),
                        ));
                    }
                }
                Some(pin) => {
                    if !script_matches.iter().any(|h| h.pin.as_ref() == Some(pin)) {
                        errors.push(TemplateError::new(
                            "handler_pin_mismatch",
                            &format!("{path}/handler_pin"),
                            format!(
                                "handler_pin for {} (registry {}, version {},                                  commit {}, source_hash {}) does not match a                                  stored registry entry; it may be stale",
                                t.handler_key,
                                pin.registry_id,
                                pin.version,
                                pin.commit_sha,
                                pin.source_hash
                            ),
                        ));
                    }
                }
            }
        }
        if !t.args.is_object() && !t.args.is_null() {
            errors.push(TemplateError::new(
                "args_not_object",
                &format!("{path}/args"),
                "handler args must be a JSON object",
            ));
        }
        scan_secret_plaintext(&t.args, &format!("{path}/args"), &mut errors);
        if t.handler_key == "raxor.agent_task" {
            validate_agent_args(t, def, &path, &mut errors);
        }
        if t.handler_key == "raxor.subagent_dispatch" {
            validate_subagent_args(t, def, &path, &mut errors);
        }
        if let Some(tmo) = t.timeout_ms {
            if tmo == 0 || tmo > 3_600_000 {
                errors.push(TemplateError::new(
                    "bounds",
                    &format!("{path}/timeout_ms"),
                    "timeout_ms must be 1..=3600000",
                ));
            }
        }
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
        if let Some(r) = &t.resources {
            let rpath = format!("{path}/resources");
            for (label, req, limit) in [
                ("memory", r.memory_request_bytes, r.memory_limit_bytes),
                ("gpu_vram", r.gpu_vram_request_bytes, r.gpu_vram_limit_bytes),
            ] {
                if req == Some(0) || limit == Some(0) {
                    errors.push(TemplateError::new(
                        "invalid_resources",
                        &rpath,
                        format!("{label} request/limit must be positive when declared"),
                    ));
                }
                if let (Some(req), Some(limit)) = (req, limit) {
                    if req > limit {
                        errors.push(TemplateError::new(
                            "invalid_resources",
                            &rpath,
                            format!("{label} request exceeds its limit"),
                        ));
                    }
                }
            }
            if let Some(c) = r.concurrency_limit {
                if c == 0 || c > 64 {
                    errors.push(TemplateError::new(
                        "invalid_resources",
                        &rpath,
                        "concurrency_limit must be 1..=64",
                    ));
                }
            }
            if !(-100..=100).contains(&r.priority) {
                errors.push(TemplateError::new(
                    "invalid_resources",
                    &rpath,
                    "priority must be -100..=100",
                ));
            }
            if let Some(qp) = &r.queue_policy {
                if !matches!(qp.as_str(), "queue" | "reject" | "require_user_decision") {
                    errors.push(TemplateError::new(
                        "invalid_resources",
                        &rpath,
                        "queue_policy must be queue|reject|require_user_decision",
                    ));
                }
            }
            for (label, value) in [
                ("cpu_class", &r.cpu_class),
                ("provider_id", &r.provider_id),
                ("model", &r.model),
            ] {
                if let Some(v) = value {
                    if v.is_empty() || v.len() > 128 {
                        errors.push(TemplateError::new(
                            "invalid_resources",
                            &rpath,
                            format!("{label} must be 1..=128 chars"),
                        ));
                    }
                }
            }
            // Declared request/limit must respect template hard limits.
            if let Some(policy) = &def.resource_policy {
                for (label, value, hard) in [
                    (
                        "memory_request_bytes",
                        r.memory_request_bytes,
                        policy.hard_memory_limit_bytes,
                    ),
                    (
                        "memory_limit_bytes",
                        r.memory_limit_bytes,
                        policy.hard_memory_limit_bytes,
                    ),
                    (
                        "gpu_vram_request_bytes",
                        r.gpu_vram_request_bytes,
                        policy.hard_vram_limit_bytes,
                    ),
                    (
                        "gpu_vram_limit_bytes",
                        r.gpu_vram_limit_bytes,
                        policy.hard_vram_limit_bytes,
                    ),
                ] {
                    if let (Some(value), Some(hard)) = (value, hard) {
                        if value > hard {
                            errors.push(TemplateError::new(
                                "invalid_resources",
                                &rpath,
                                format!("{label} exceeds template hard limit"),
                            ));
                        }
                    }
                }
            }
        }
        if let Some(r) = &t.resources {
            let rpath = format!("{path}/resources");
            for (label, req, limit) in [
                ("memory", r.memory_request_bytes, r.memory_limit_bytes),
                ("gpu_vram", r.gpu_vram_request_bytes, r.gpu_vram_limit_bytes),
            ] {
                if req == Some(0) || limit == Some(0) {
                    errors.push(TemplateError::new(
                        "invalid_resources",
                        &rpath,
                        format!("{label} request/limit must be positive when declared"),
                    ));
                }
                if let (Some(req), Some(limit)) = (req, limit) {
                    if req > limit {
                        errors.push(TemplateError::new(
                            "invalid_resources",
                            &rpath,
                            format!("{label} request exceeds its limit"),
                        ));
                    }
                }
            }
            if let Some(c) = r.concurrency_limit {
                if c == 0 || c > 64 {
                    errors.push(TemplateError::new(
                        "invalid_resources",
                        &rpath,
                        "concurrency_limit must be 1..=64",
                    ));
                }
            }
            if !(-100..=100).contains(&r.priority) {
                errors.push(TemplateError::new(
                    "invalid_resources",
                    &rpath,
                    "priority must be -100..=100",
                ));
            }
            if let Some(qp) = &r.queue_policy {
                if !matches!(qp.as_str(), "queue" | "reject" | "require_user_decision") {
                    errors.push(TemplateError::new(
                        "invalid_resources",
                        &rpath,
                        "queue_policy must be queue|reject|require_user_decision",
                    ));
                }
            }
            for (label, value) in [
                ("cpu_class", &r.cpu_class),
                ("provider_id", &r.provider_id),
                ("model", &r.model),
            ] {
                if let Some(v) = value {
                    if v.is_empty() || v.len() > 128 {
                        errors.push(TemplateError::new(
                            "invalid_resources",
                            &rpath,
                            format!("{label} must be 1..=128 chars"),
                        ));
                    }
                }
            }
            // Declared request/limit must respect template hard limits.
            if let Some(policy) = &def.resource_policy {
                for (label, value, hard) in [
                    (
                        "memory_request_bytes",
                        r.memory_request_bytes,
                        policy.hard_memory_limit_bytes,
                    ),
                    (
                        "memory_limit_bytes",
                        r.memory_limit_bytes,
                        policy.hard_memory_limit_bytes,
                    ),
                    (
                        "gpu_vram_request_bytes",
                        r.gpu_vram_request_bytes,
                        policy.hard_vram_limit_bytes,
                    ),
                    (
                        "gpu_vram_limit_bytes",
                        r.gpu_vram_limit_bytes,
                        policy.hard_vram_limit_bytes,
                    ),
                ] {
                    if let (Some(value), Some(hard)) = (value, hard) {
                        if value > hard {
                            errors.push(TemplateError::new(
                                "invalid_resources",
                                &rpath,
                                format!("{label} exceeds template hard limit"),
                            ));
                        }
                    }
                }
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

    if let Some(policy) = &def.resource_policy {
        if policy.hard_memory_limit_bytes == Some(0) || policy.hard_vram_limit_bytes == Some(0) {
            errors.push(TemplateError::new(
                "invalid_resources",
                "/resource_policy",
                "hard limits must be positive when declared",
            ));
        }
        if let Some(c) = policy.max_concurrency {
            if c == 0 || c > 64 {
                errors.push(TemplateError::new(
                    "invalid_resources",
                    "/resource_policy/max_concurrency",
                    "max_concurrency must be 1..=64",
                ));
            }
        }
        if policy.allowed_providers.len() > 32 || policy.allowed_models.len() > 32 {
            errors.push(TemplateError::new(
                "invalid_resources",
                "/resource_policy",
                "allowed_providers/allowed_models at most 32 entries",
            ));
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// Parse + size-bound + validate a template definition from JSON
/// (builtin handlers only).
pub fn parse_template(value: &Value) -> Result<TemplateDefinition, Vec<TemplateError>> {
    parse_template_impl(value, &[], true)
}

/// Authoring parse against builtin + extra (script) handlers. A
/// script transition may omit `handler_pin` here — the server
/// auto-pins it from the current registry at save time and then
/// strict-validates with [`validate_template_with_handlers`]. An
/// explicit pin must already match an entry in `extra`; a stale
/// pin is rejected, never silently re-pinned.
pub fn parse_template_with_handlers(
    value: &Value,
    extra: &[RegisteredHandler],
) -> Result<TemplateDefinition, Vec<TemplateError>> {
    parse_template_impl(value, extra, false)
}

fn parse_template_impl(
    value: &Value,
    extra: &[RegisteredHandler],
    require_pin: bool,
) -> Result<TemplateDefinition, Vec<TemplateError>> {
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
    validate_template_impl(&def, extra, require_pin)?;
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

        // Pilot: agent_task is server-dispatched (ACP executor), not
        // a builtin body; only proven no-effect failures retry.
        let spec = lookup_handler("raxor.agent_task", 1).unwrap();
        assert_eq!(spec.effect_class, EffectClass::ExternalNonIdempotent);
        assert!(spec
            .retryable_error_classes
            .contains(&"agent_error".to_string()));
        let err = execute_builtin("raxor.agent_task", &json!({}), &inputs, &ctx).unwrap_err();
        assert_eq!(err.error_class, "internal");
        for key in [
            "builtin.validate",
            "builtin.map",
            "builtin.join",
            "builtin.copy_artifact",
            "builtin.latest_file",
            "builtin.read_first_line",
        ] {
            assert!(lookup_handler(key, 1).is_some(), "{key}");
        }
        // Workspace file handlers are read-only local-idempotent
        // (retry-safe, no review) and server-dispatched: the pure
        // builtin body refuses them typed, never guesses a root.
        for key in ["builtin.latest_file", "builtin.read_first_line"] {
            let spec = lookup_handler(key, 1).unwrap();
            assert_eq!(spec.effect_class, EffectClass::LocalIdempotent, "{key}");
            let err = execute_builtin(key, &json!({}), &inputs, &ctx).unwrap_err();
            assert_eq!(err.error_class, "internal", "{key}");
        }
        // Seeded example definition validates and its params
        // default directory="." / recursive=false.
        let def = latest_file_first_row_definition(".", false);
        validate_template(&def).unwrap();
        let keys: Vec<&str> = def.transitions.iter().map(|t| t.key.as_str()).collect();
        assert_eq!(keys, ["latest_file", "read_first_line"]);
        let params = validate_params(&def, &json!({})).unwrap();
        assert_eq!(params, json!({"directory": ".", "recursive": false}));
        let params =
            validate_params(&def, &json!({"directory": "data", "recursive": true})).unwrap();
        assert_eq!(params, json!({"directory": "data", "recursive": true}));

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
    #[test]
    fn agent_args_context_package_and_policy_validation() {
        // §15.8: explicit bounded package; params opt-in per field.
        let mut def = sample_def();
        def.transitions[1].handler_key = "raxor.agent_task".into();
        def.transitions[1].args = json!({
            "profile_id": "default", "profile_revision": 2,
            "instruction": "summarize",
            "context_policy": {
                "include_params": ["name"],
                "include_tokens": ["checked"],
                "max_bytes": 4096,
                "history": {"mode": "none"}
            }
        });
        validate_template(&def).unwrap();
        let parsed = parse_agent_args(&def.transitions[1].args).unwrap();
        assert_eq!(parsed.profile_revision, Some(2));
        let selected = select_params(
            &parsed.context_policy,
            &json!({"name": "li", "count": 2, "api": {"secret_ref": "vault://k"}}),
        );
        assert_eq!(selected, json!({"name": "li"}));
        let (package, hash) = build_context_package(
            "run-1",
            "map",
            1,
            "summarize",
            &parsed.context_policy,
            selected,
            json!({"checked": {"x": 1}}),
            vec![],
        )
        .unwrap();
        assert_eq!(package["history"], json!([]));
        assert!(package["note"]
            .as_str()
            .unwrap()
            .contains("Only the fields"));
        assert_eq!(hash.len(), 64);
        // Oversized package fails typed, never truncates silently.
        let mut tight = parsed.context_policy.clone();
        tight.max_bytes = 256;
        let err = build_context_package(
            "run-1",
            "map",
            1,
            &"x".repeat(500),
            &tight,
            json!({}),
            json!({}),
            vec![],
        )
        .unwrap_err();
        assert_eq!(err.error_class, "context_too_large");
        // Undeclared param / history mode / unbounded expand rejected.
        def.transitions[1].args["context_policy"]["include_params"] = json!(["nope"]);
        assert!(validate_template(&def).is_err());
        def.transitions[1].args["context_policy"]["include_params"] = json!("none");
        def.transitions[1].args["context_policy"]["history"] = json!({"mode": "everything"});
        assert!(validate_template(&def).is_err());
        def.transitions[1].args["context_policy"]["history"] = json!({"mode": "none"});
        def.transitions[1].args["expand"] = json!(true);
        assert!(validate_template(&def).is_err(), "expand needs bounds");
        def.bounds.max_dynamic_nodes = 32;
        def.bounds.max_depth = 2;
        validate_template(&def).unwrap();
    }

    #[test]
    fn expansion_overlay_bounds_and_replay_union() {
        let mut def = sample_def();
        def.bounds.max_dynamic_nodes = 16;
        def.bounds.max_depth = 1;
        let children = parse_child_work(
            "plan:\n```json\n{\"children\":[{\"key\":\"a\",\"handler_key\":\"builtin.map\",\"args\":{\"set\":{\"v\":1}}},{\"key\":\"b\",\"handler_key\":\"builtin.map\"}]}\n```",
        )
        .unwrap();
        assert_eq!(children.len(), 2);
        let overlay = build_expansion_overlay(
            &def,
            "map",
            &["done".to_string()],
            "x1",
            &children,
            0,
            0,
            &json!({"text": "plan"}),
        )
        .unwrap();
        assert_eq!(overlay["added_nodes"], json!(7));
        let merged = merge_definition(&def, std::slice::from_ref(&overlay));
        assert!(merged.transition("exp-x1-a").is_some());
        assert!(merged.transition("exp-x1-join").is_some());
        assert_eq!(merged.outputs_of("exp-x1-join"), vec!["done".to_string()]);
        // Replay is idempotent (union dedups by key).
        let merged2 = merge_definition(&merged, &[overlay]);
        assert_eq!(merged2.transitions.len(), merged.transitions.len());
        // Bounds: node budget, depth, unknown handler, duplicate key.
        assert!(build_expansion_overlay(
            &def,
            "map",
            &["done".into()],
            "x2",
            &children,
            12,
            0,
            &json!({})
        )
        .is_err());
        assert!(build_expansion_overlay(
            &def,
            "map",
            &["done".into()],
            "x3",
            &children,
            0,
            1,
            &json!({})
        )
        .is_err());
        let bad = vec![json!({"key": "a", "handler_key": "nope"})];
        assert!(build_expansion_overlay(
            &def,
            "map",
            &["done".into()],
            "x4",
            &bad,
            0,
            0,
            &json!({})
        )
        .is_err());
        let dup = vec![
            json!({"key": "a", "handler_key": "builtin.map"}),
            json!({"key": "a", "handler_key": "builtin.map"}),
        ];
        assert!(build_expansion_overlay(
            &def,
            "map",
            &["done".into()],
            "x5",
            &dup,
            0,
            0,
            &json!({})
        )
        .is_err());
    }

    #[test]
    fn reconciliation_classification() {
        use ReconciliationClass::*;
        assert_eq!(
            classify_reconciliation("raxor.agent_task", true, false, true),
            WaitingForUser
        );
        assert_eq!(
            classify_reconciliation("raxor.agent_task", true, true, false),
            Queryable
        );
        assert_eq!(
            classify_reconciliation("raxor.agent_task", false, false, false),
            SafelyRetryable
        );
        assert_eq!(
            classify_reconciliation("raxor.agent_task", true, false, false),
            Unknown
        );
        assert_eq!(
            classify_reconciliation("builtin.map", true, false, false),
            SafelyRetryable
        );
        assert_eq!(
            classify_reconciliation("builtin.copy_artifact", true, false, false),
            SafelyRetryable
        );
    }
}
