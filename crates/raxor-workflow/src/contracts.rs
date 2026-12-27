//! Contract runtime + publish checks (RSI-PLAN §3/§7, Wave 3).
//!
//! Contracts stay a sidecar on the template revision (decision:
//! no contracts field inside `TemplateDefinition` /
//! `raxor.workflow-template.v1`; the revision row carries
//! `contracts_json` + `contracts_hash`, migration 0027). This
//! module is pure: evaluation of `requires`/`ensures`, `$param`
//! placeholder resolution, publish-time cross-checks (effect
//! declaration vs registered handler, tier-guard lint), and the
//! observed-vs-declared effect audit. The server executor wires
//! these into dispatch (pre-check), completion (post-check) and
//! `contract_violation` routing; nothing here does I/O.

use crate::dsl::{ContractExpr, TransitionContract, EFFECT_ATOMS};
use crate::template::{
    canonical_json, lookup_handler, sha256_hex, EffectClass, EvalContext, HandlerFailure,
    RegisteredHandler, TemplateDefinition,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

pub const CONTRACT_VIOLATION: &str = "contract_violation";
/// Tiers allowed past a thesis/publish tier guard (fina rule:
/// fast-glance never silently becomes verified).
pub const VERIFIED_TIERS: &[&str] = &["tier2_llm", "human_verified"];
pub const ALL_TIERS: &[&str] = &["tier0_lexicon", "tier1_onnx", "tier2_llm", "human_verified"];

pub fn contracts_hash(contracts: &[TransitionContract]) -> String {
    let v = serde_json::to_value(contracts).unwrap_or(Value::Null);
    sha256_hex(canonical_json(&v).as_bytes())
}

pub fn effect_class_atom(class: EffectClass) -> &'static str {
    match class {
        EffectClass::Pure => "pure",
        EffectClass::LocalIdempotent => "local_idempotent",
        EffectClass::ExternalNonIdempotent => "external_non_idempotent",
    }
}

/// Resolve `{"$param": "name"}` placeholders (DSL `params.x` arg
/// values, RSI-PLAN §2.3) against run params, recursively.
/// A placeholder is an object with exactly that one key. Missing
/// param is a typed validation failure, never a silent null.
/// A param whose value is a `secret_ref` object is refused:
/// secrets travel by reference through grants, never substituted
/// into handler args (plaintext never in a template/args).
pub fn resolve_param_placeholders(value: &Value, params: &Value) -> Result<Value, HandlerFailure> {
    match value {
        Value::Object(map) => {
            if map.len() == 1 {
                if let Some(name) = map.get("$param").and_then(|v| v.as_str()) {
                    let resolved = params.get(name).cloned().ok_or_else(|| HandlerFailure {
                        error_class: "validation".into(),
                        message: format!("$param placeholder references missing param {name:?}"),
                        retryable: false,
                    })?;
                    if resolved.get("secret_ref").is_some() {
                        return Err(HandlerFailure {
                            error_class: "validation".into(),
                            message: format!(
                                "$param {name:?} is a secret_ref; secrets are not \
                                 substituted into handler args"
                            ),
                            retryable: false,
                        });
                    }
                    return Ok(resolved);
                }
            }
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                out.insert(k.clone(), resolve_param_placeholders(v, params)?);
            }
            Ok(Value::Object(out))
        }
        Value::Array(items) => Ok(Value::Array(
            items
                .iter()
                .map(|v| resolve_param_placeholders(v, params))
                .collect::<Result<Vec<_>, _>>()?,
        )),
        other => Ok(other.clone()),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContractEval {
    pub passed: bool,
    /// Human-readable first failing clause, e.g.
    /// `eq /output/tier == "tier2_llm" (got "tier1_onnx")`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_clause: Option<String>,
}

fn resolve_path(
    path: &str,
    params: &Value,
    tokens: &HashMap<String, Value>,
    output: Option<&Value>,
) -> Option<Value> {
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let (root, rest): (&Value, &[&str]) = match segments.first().copied() {
        Some("params") => (params, &segments[1..]),
        Some("output") => (output?, &segments[1..]),
        Some("tokens") => {
            let place = segments.get(1)?;
            (tokens.get(*place)?, &segments[2..])
        }
        _ => return None,
    };
    let mut cur = root.clone();
    for seg in rest {
        let seg = seg.replace("~1", "/").replace("~0", "~");
        cur = match &cur {
            Value::Object(map) => map.get(&seg)?.clone(),
            Value::Array(items) => items.get(seg.parse::<usize>().ok()?)?.clone(),
            _ => return None,
        };
    }
    Some(cur)
}

fn scalar_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        _ => a == b && std::mem::discriminant(a) == std::mem::discriminant(b),
    }
}

/// Evaluate a contract expression. Roots: `/params`, `/tokens/<place>`
/// (requires) and `/output`, `/params` (ensures); an unknown root
/// resolves missing, so `exists` fails rather than passing open.
pub fn eval_contract(
    expr: &ContractExpr,
    params: &Value,
    tokens: &HashMap<String, Value>,
    output: Option<&Value>,
) -> ContractEval {
    let fail = |clause: String| ContractEval {
        passed: false,
        failed_clause: Some(clause),
    };
    let pass = ContractEval {
        passed: true,
        failed_clause: None,
    };
    match expr {
        ContractExpr::Always => pass,
        ContractExpr::Exists { path } => {
            if resolve_path(path, params, tokens, output).is_some() {
                pass
            } else {
                fail(format!("exists {path} (missing)"))
            }
        }
        ContractExpr::Eq { path, value } => match resolve_path(path, params, tokens, output) {
            Some(got) if scalar_eq(&got, value) => pass,
            got => fail(format!(
                "eq {path} == {value} (got {})",
                got.map(|v| v.to_string())
                    .unwrap_or_else(|| "missing".into())
            )),
        },
        ContractExpr::Neq { path, value } => match resolve_path(path, params, tokens, output) {
            Some(got) if !scalar_eq(&got, value) => pass,
            got => fail(format!(
                "neq {path} != {value} (got {})",
                got.map(|v| v.to_string())
                    .unwrap_or_else(|| "missing".into())
            )),
        },
        ContractExpr::In { path, values } => match resolve_path(path, params, tokens, output) {
            Some(got) if values.iter().any(|v| scalar_eq(&got, v)) => pass,
            got => fail(format!(
                "in {path} in {} (got {})",
                Value::Array(values.clone()),
                got.map(|v| v.to_string())
                    .unwrap_or_else(|| "missing".into())
            )),
        },
        ContractExpr::Gt { path, value } => {
            match resolve_path(path, params, tokens, output).and_then(|v| v.as_f64()) {
                Some(n) if n.is_finite() && value.is_finite() && n > *value => pass,
                got => fail(format!("gt {path} > {value} (got {got:?})")),
            }
        }
        ContractExpr::Lt { path, value } => {
            match resolve_path(path, params, tokens, output).and_then(|v| v.as_f64()) {
                Some(n) if n.is_finite() && value.is_finite() && n < *value => pass,
                got => fail(format!("lt {path} < {value} (got {got:?})")),
            }
        }
        ContractExpr::AllOf { args } => {
            for a in args {
                let r = eval_contract(a, params, tokens, output);
                if !r.passed {
                    return r;
                }
            }
            pass
        }
        ContractExpr::AnyOf { args } => {
            let mut clauses = Vec::new();
            for a in args {
                let r = eval_contract(a, params, tokens, output);
                if r.passed {
                    return pass;
                }
                if let Some(c) = r.failed_clause {
                    clauses.push(c);
                }
            }
            fail(format!("any_of [{}]", clauses.join("; ")))
        }
        ContractExpr::Not { arg } => {
            if eval_contract(arg, params, tokens, output).passed {
                fail("not (inner clause held)".into())
            } else {
                pass
            }
        }
    }
}

/// Convenience for the executor's guard-shaped context.
pub fn eval_contract_ctx(
    expr: &ContractExpr,
    ctx: &EvalContext,
    output: Option<&Value>,
) -> ContractEval {
    eval_contract(expr, ctx.params, ctx.tokens, output)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContractFinding {
    pub severity: String, // "error" | "warning"
    pub code: String,
    pub transition: String,
    pub message: String,
}

fn finding(severity: &str, code: &str, transition: &str, message: String) -> ContractFinding {
    ContractFinding {
        severity: severity.into(),
        code: code.into(),
        transition: transition.into(),
        message,
    }
}

fn expr_paths(expr: &ContractExpr, out: &mut Vec<String>) {
    match expr {
        ContractExpr::Exists { path }
        | ContractExpr::Eq { path, .. }
        | ContractExpr::Neq { path, .. }
        | ContractExpr::In { path, .. }
        | ContractExpr::Gt { path, .. }
        | ContractExpr::Lt { path, .. } => out.push(path.clone()),
        ContractExpr::AllOf { args } | ContractExpr::AnyOf { args } => {
            args.iter().for_each(|a| expr_paths(a, out))
        }
        ContractExpr::Not { arg } => expr_paths(arg, out),
        ContractExpr::Always => {}
    }
}

/// Does the expression contain a tier guard clause
/// (`<path>/tier in [verified…]` or `== verified`) at top level or
/// under `all_of`? A guard buried under `any_of`/`not` does not
/// count: it does not actually constrain the tier.
fn has_tier_guard(expr: &ContractExpr) -> bool {
    match expr {
        ContractExpr::Eq { path, value } => {
            path.ends_with("/tier") && value.as_str().is_some_and(|t| VERIFIED_TIERS.contains(&t))
        }
        ContractExpr::In { path, values } => {
            path.ends_with("/tier")
                && !values.is_empty()
                && values
                    .iter()
                    .all(|v| v.as_str().is_some_and(|t| VERIFIED_TIERS.contains(&t)))
        }
        ContractExpr::AllOf { args } => args.iter().any(has_tier_guard),
        _ => false,
    }
}

/// Does `ensures` raise/verify tier (the named review transition
/// exempt from the tier-guard lint on its claim input)?
fn ensures_verified_tier(expr: &ContractExpr) -> bool {
    match expr {
        ContractExpr::Eq { path, value } => {
            path == "/output/tier" && value.as_str().is_some_and(|t| VERIFIED_TIERS.contains(&t))
        }
        ContractExpr::In { path, values } => {
            path == "/output/tier"
                && !values.is_empty()
                && values
                    .iter()
                    .all(|v| v.as_str().is_some_and(|t| VERIFIED_TIERS.contains(&t)))
        }
        ContractExpr::AllOf { args } => args.iter().any(ensures_verified_tier),
        _ => false,
    }
}

fn is_claim_color(color: &Option<String>) -> bool {
    color
        .as_deref()
        .is_some_and(|c| c.eq_ignore_ascii_case("claim") || c.eq_ignore_ascii_case("claims"))
}

/// Publish-time contract checks (RSI-PLAN §3.2/§5.3). Error
/// findings block publish; warnings publish with the report.
/// `registered` is builtin-external handlers (script registry);
/// builtin specs resolve via `lookup_handler`.
pub fn validate_contracts(
    def: &TemplateDefinition,
    contracts: &[TransitionContract],
    registered: &[RegisteredHandler],
) -> Vec<ContractFinding> {
    let mut out = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for contract in contracts {
        let key = contract.transition.as_str();
        if !seen.insert(key) {
            out.push(finding(
                "error",
                "contract_duplicate",
                key,
                format!("duplicate contract for transition {key}"),
            ));
            continue;
        }
        let Some(transition) = def.transition(key) else {
            out.push(finding(
                "error",
                "contract_unknown_transition",
                key,
                format!("contract names unknown transition {key}"),
            ));
            continue;
        };
        // Root discipline + input-place discipline.
        let inputs: HashSet<String> = def
            .inputs_of(key)
            .into_iter()
            .chain(def.read_inputs_of(key))
            .collect();
        if let Some(req) = &contract.requires {
            let mut paths = Vec::new();
            expr_paths(req, &mut paths);
            for p in &paths {
                if p.starts_with("/output") {
                    out.push(finding(
                        "error",
                        "contract_root",
                        key,
                        format!("requires path {p} roots at /output; requires may use /params and /tokens/<input-place>"),
                    ));
                } else if let Some(rest) = p.strip_prefix("/tokens/") {
                    let place = rest.split('/').next().unwrap_or("");
                    if !inputs.contains(place) {
                        out.push(finding(
                            "error",
                            "contract_token_place",
                            key,
                            format!("requires path {p} names place {place} which is not an input of transition {key}"),
                        ));
                    }
                } else if !p.starts_with("/params") {
                    out.push(finding(
                        "error",
                        "contract_root",
                        key,
                        format!("requires path {p} must root at /params or /tokens/<input-place>"),
                    ));
                }
            }
        }
        if let Some(ens) = &contract.ensures {
            let mut paths = Vec::new();
            expr_paths(ens, &mut paths);
            for p in &paths {
                if !p.starts_with("/output") && !p.starts_with("/params") {
                    out.push(finding(
                        "error",
                        "contract_root",
                        key,
                        format!("ensures path {p} must root at /output or /params"),
                    ));
                }
            }
        }
        // Effect atoms + cross-check vs the registered handler.
        for atom in &contract.effects {
            if !EFFECT_ATOMS.contains(&atom.as_str()) {
                out.push(finding(
                    "error",
                    "contract_effect_atom",
                    key,
                    format!("unknown effect atom {atom:?}"),
                ));
            }
        }
        let builtin = lookup_handler(&transition.handler_key, transition.handler_schema_version);
        let script = registered.iter().find(|h| {
            h.spec.handler_key == transition.handler_key
                && h.spec.schema_version == transition.handler_schema_version
                && (transition.handler_pin.is_none()
                    || h.pin.as_ref() == transition.handler_pin.as_ref())
        });
        let spec_class = builtin
            .as_ref()
            .map(|s| s.effect_class)
            .or_else(|| script.map(|h| h.spec.effect_class));
        if !contract.effects.is_empty() {
            if let Some(class) = spec_class {
                let actual = effect_class_atom(class);
                let declared_classes: Vec<&str> = contract
                    .effects
                    .iter()
                    .map(|s| s.as_str())
                    .filter(|a| ["pure", "local_idempotent", "external_non_idempotent"].contains(a))
                    .collect();
                // Under-declaration is the blocking direction
                // (R5 manifest rule): claiming purer than the
                // handler is. Over-declaring is a warning.
                let rank = |a: &str| match a {
                    "pure" => 0,
                    "local_idempotent" => 1,
                    _ => 2,
                };
                for declared in &declared_classes {
                    if rank(declared) < rank(actual) {
                        out.push(finding(
                            "error",
                            "contract_effect_underdeclared",
                            key,
                            format!(
                                "declared effect {declared} but handler {} is {actual}",
                                transition.handler_key
                            ),
                        ));
                    } else if rank(declared) > rank(actual) {
                        out.push(finding(
                            "warning",
                            "contract_effect_overdeclared",
                            key,
                            format!(
                                "declared effect {declared} but handler {} is {actual}",
                                transition.handler_key
                            ),
                        ));
                    }
                }
                if declared_classes.is_empty() {
                    out.push(finding(
                        "warning",
                        "contract_effect_class_missing",
                        key,
                        format!(
                            "effects declared without an effect-class atom; handler {} is {actual}",
                            transition.handler_key
                        ),
                    ));
                }
            }
            if let Some(h) = script {
                if h.network && !contract.effects.iter().any(|e| e == "network") {
                    out.push(finding(
                        "error",
                        "contract_effect_underdeclared",
                        key,
                        format!(
                            "handler {} declares permissions.network but contract effects omit network",
                            transition.handler_key
                        ),
                    ));
                }
                if h.workspace_permission == "write"
                    && !contract.effects.iter().any(|e| e == "fs.write")
                {
                    out.push(finding(
                        "error",
                        "contract_effect_underdeclared",
                        key,
                        format!(
                            "handler {} declares workspace write but contract effects omit fs.write",
                            transition.handler_key
                        ),
                    ));
                }
                if h.workspace_permission == "read"
                    && !contract
                        .effects
                        .iter()
                        .any(|e| e == "fs.read" || e == "fs.write")
                {
                    out.push(finding(
                        "error",
                        "contract_effect_underdeclared",
                        key,
                        format!(
                            "handler {} declares workspace read but contract effects omit fs.read",
                            transition.handler_key
                        ),
                    ));
                }
            }
        }
    }
    // Tier-guard lint (§5.3): a thesis/publish transition consuming
    // Claim-colored tokens must guard tier to verified, unless it
    // is itself the named review transition (ensures verified
    // tier). Scoped to publish/thesis handlers+labels so triage /
    // review transitions consuming fast-glance claims stay legal.
    for transition in &def.transitions {
        let consumes_claim = def
            .inputs_of(&transition.key)
            .iter()
            .chain(def.read_inputs_of(&transition.key).iter())
            .any(|place| {
                def.place(place)
                    .is_some_and(|p| is_claim_color(&p.color_set))
            });
        if !consumes_claim {
            continue;
        }
        let hay = format!(
            "{} {} {}",
            transition.key,
            transition.handler_key,
            transition.label.as_deref().unwrap_or("")
        )
        .to_lowercase();
        if !(hay.contains("publish") || hay.contains("thesis")) {
            continue;
        }
        let contract = contracts.iter().find(|c| c.transition == transition.key);
        let guarded = contract
            .and_then(|c| c.requires.as_ref())
            .is_some_and(has_tier_guard);
        let raiser = contract
            .and_then(|c| c.ensures.as_ref())
            .is_some_and(ensures_verified_tier);
        if !guarded && !raiser {
            out.push(finding(
                "error",
                "tier_guard_missing",
                &transition.key,
                format!(
                    "transition {} consumes Claim tokens for publish/thesis without \
                     requires tier in [\"tier2_llm\",\"human_verified\"] (fast-glance \
                     tiers must not reach publish/thesis)",
                    transition.key
                ),
            ));
        }
    }
    out
}

/// Observed-vs-declared effect audit (§7). Returns undeclared
/// observed atoms. `approval` is observed-but-not-required to be
/// declared in the DSL example shape, so callers treat it as
/// audit-only; this function reports it and the executor decides.
pub fn audit_effects(declared: &[String], observed: &[String]) -> Vec<String> {
    let declared: HashSet<&str> = declared.iter().map(|s| s.as_str()).collect();
    let mut out: Vec<String> = observed
        .iter()
        .filter(|o| !declared.contains(o.as_str()))
        .cloned()
        .collect();
    out.sort();
    out.dedup();
    out
}

/// JSON payload for contract events (hashes, never raw payloads:
/// provenance without copying token/output content into events
/// beyond what TransitionCompleted already carries).
pub fn contract_event_payload(
    transition_key: &str,
    phase: &str,
    eval: &ContractEval,
    input_hash: &str,
    output_hash: Option<&str>,
) -> Value {
    json!({
        "transition_key": transition_key,
        "phase": phase,
        "passed": eval.passed,
        "failed_clause": eval.failed_clause,
        "input_hash": input_hash,
        "output_hash": output_hash,
    })
}

pub fn value_hash(v: &Value) -> String {
    sha256_hex(canonical_json(v).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsl::compile;

    fn tokens(pairs: &[(&str, Value)]) -> HashMap<String, Value> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    }

    #[test]
    fn param_placeholders_resolve_recursively_and_fail_typed() {
        let params = json!({"topic": "rates", "n": 3, "key": {"secret_ref": "x"}});
        let args = json!({"a": {"$param": "topic"}, "b": [{"$param": "n"}], "c": {"$param": "topic", "other": 1}});
        let out = resolve_param_placeholders(&args, &params).unwrap();
        assert_eq!(out["a"], json!("rates"));
        assert_eq!(out["b"][0], json!(3));
        // Not exactly-one-key: left as data, inner still resolved.
        assert_eq!(out["c"]["$param"], json!("topic"));
        let err = resolve_param_placeholders(&json!({"$param": "nope"}), &params).unwrap_err();
        assert_eq!(err.error_class, "validation");
        assert!(!err.retryable);
        let err = resolve_param_placeholders(&json!({"$param": "key"}), &params).unwrap_err();
        assert!(err.message.contains("secret_ref"), "{}", err.message);
    }

    #[test]
    fn ensures_eval_reports_failed_clause() {
        let expr: ContractExpr =
            serde_json::from_value(json!({"op":"eq","path":"/output/tier","value":"tier2_llm"}))
                .unwrap();
        let ok = eval_contract(
            &expr,
            &json!({}),
            &tokens(&[]),
            Some(&json!({"tier":"tier2_llm"})),
        );
        assert!(ok.passed);
        let bad = eval_contract(
            &expr,
            &json!({}),
            &tokens(&[]),
            Some(&json!({"tier":"tier1_onnx"})),
        );
        assert!(!bad.passed);
        assert!(bad.failed_clause.unwrap().contains("tier1_onnx"));
        let req: ContractExpr = serde_json::from_value(
            json!({"op":"in","path":"/tokens/claims/tier","values":["tier2_llm","human_verified"]}),
        )
        .unwrap();
        assert!(
            eval_contract(
                &req,
                &json!({}),
                &tokens(&[("claims", json!({"tier":"human_verified"}))]),
                None
            )
            .passed
        );
        assert!(
            !eval_contract(
                &req,
                &json!({}),
                &tokens(&[("claims", json!({"tier":"tier0_lexicon"}))]),
                None
            )
            .passed
        );
    }

    #[test]
    fn effect_underdeclaration_blocks_and_tier_lint_fires() {
        let src = "\
workflow demo {
  net {
    place start start color Claim;
    place done end;
    transition publish_pack = handler raxor.agent_task(profile_id = \"default\", instruction = \"x\")
      effects [pure];
    arc start -> publish_pack;
    arc publish_pack -> done;
  }
}
";
        let compiled = compile(src).unwrap();
        let findings = validate_contracts(&compiled.definition, &compiled.contracts, &[]);
        let codes: Vec<&str> = findings.iter().map(|f| f.code.as_str()).collect();
        assert!(
            codes.contains(&"contract_effect_underdeclared"),
            "{findings:?}"
        );
        assert!(codes.contains(&"tier_guard_missing"), "{findings:?}");
        assert!(findings.iter().all(|f| f.severity == "error"));
    }

    #[test]
    fn tier_guard_and_review_raiser_pass_lint() {
        let src = "\
workflow demo {
  net {
    place start start color Claim;
    place done end;
    transition publish_pack = handler builtin.map()
      requires tokens.start.tier in [\"tier2_llm\", \"human_verified\"]
      effects [pure];
    arc start -> publish_pack;
    arc publish_pack -> done;
  }
}
";
        let compiled = compile(src).unwrap();
        let findings = validate_contracts(&compiled.definition, &compiled.contracts, &[]);
        assert!(findings.is_empty(), "{findings:?}");
    }

    #[test]
    fn audit_reports_undeclared_only() {
        assert_eq!(
            audit_effects(
                &["pure".into()],
                &["pure".into(), "network".into(), "network".into()]
            ),
            vec!["network".to_string()]
        );
    }
}
