//! Workflow DSL editor API (RSI-PLAN §4, Wave 2).
//!
//! The server is the single validator: the CodeMirror editor never
//! re-implements DSL parsing/validation in TypeScript. Two
//! owner-scoped, workflow-flag-gated endpoints:
//!
//! - `POST /api/v1/workflows/dsl/check` `{source}` — lex/parse/
//!   compile (`raxor_workflow::dsl`), then template validation
//!   against builtin + the owner's current script handlers (on an
//!   auto-pinned copy, mirroring the publish path; the returned
//!   definition is the unpinned compiled IR, pins are applied at
//!   publish as today), then R2 static analysis. Always 200 for a
//!   well-formed request: findings are diagnostics
//!   `{line, col, severity, code, message, transitions?, places?}`
//!   (1-based line/col; validation/analysis findings are mapped to
//!   the transition's source span when known, else line 1 col 1),
//!   plus `ok`, `name`, `definition`, `contracts`, `source_spans`
//!   (`[{transition, line, col}]`, editor↔diagram sync) and the
//!   analysis report. A parse/compile error is one error diagnostic
//!   and no definition.
//! - `POST /api/v1/workflows/dsl/decompile` `{name, definition,
//!   contracts?}` — canonical net-form DSL text for prefill, with
//!   `lossy: [..]` naming anything the text cannot represent
//!   (`resources`, `resource_policy`, a name that is not a DSL
//!   identifier). Lossy is labelled, never silent (RSI-PLAN §2.4).
//!
//! Nothing is saved by either endpoint; publish stays the existing
//! template path with its identical gates. Contracts are checked
//! here as declarations + guard projection; storing/monitoring
//! them is Wave 3 (RSI-PLAN §3/§7), and the UI labels that.

use crate::auth::AuthIdentity;
use crate::routes::{err, ApiResult};
use crate::workflows::{gate, owner};
use crate::AppState;
use axum::{
    extract::{Extension, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use raxor_workflow::analysis::Severity;
use raxor_workflow::dsl::{compile, decompile, TransitionContract};
use raxor_workflow::template::{
    validate_template_with_handlers, TemplateDefinition, MAX_TEMPLATE_BYTES,
};
use serde_json::{json, Value};
use std::collections::HashMap;

/// DSL source cap: same order as the template cap; the compiled IR
/// is separately bounded by template validation.
const MAX_DSL_BYTES: usize = 256 * 1024;

fn diagnostic(
    line: usize,
    col: usize,
    severity: &str,
    code: &str,
    message: impl Into<String>,
) -> Value {
    json!({
        "line": line.max(1),
        "col": col.max(1),
        "severity": severity,
        "code": code,
        "message": message.into(),
    })
}

/// Transition key named by a template-validation error path such as
/// `/transitions/2/handler_key`, resolved against the definition.
fn transition_at_path<'a>(def: &'a TemplateDefinition, path: &str) -> Option<&'a str> {
    let mut parts = path.split('/').filter(|p| !p.is_empty());
    if parts.next()? != "transitions" {
        return None;
    }
    let idx: usize = parts.next()?.parse().ok()?;
    def.transitions.get(idx).map(|t| t.key.as_str())
}

pub async fn check_dsl(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let source = body
        .get("source")
        .and_then(|v| v.as_str())
        .ok_or_else(|| err(StatusCode::BAD_REQUEST, "source is required"))?;
    if source.len() > MAX_DSL_BYTES {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!("source exceeds {MAX_DSL_BYTES} bytes"),
        ));
    }
    let compiled = match compile(source) {
        Ok(c) => c,
        Err(e) => {
            return Ok(Json(json!({
                "ok": false,
                "diagnostics": [diagnostic(e.line, e.col, "error", "dsl", e.message)],
                "name": Value::Null,
                "definition": Value::Null,
                "contracts": [],
                "source_spans": [],
                "analysis": Value::Null,
            }))
            .into_response());
        }
    };
    let spans: HashMap<&str, (usize, usize)> = compiled
        .source_spans
        .iter()
        .map(|(k, l, c)| (k.as_str(), (*l, *c)))
        .collect();
    let span_of = |key: Option<&str>| -> (usize, usize) {
        key.and_then(|k| spans.get(k).copied()).unwrap_or((1, 1))
    };
    let mut diagnostics: Vec<Value> = Vec::new();

    // Validation mirrors publish (auto-pin script handlers from the
    // owner's current registry on a copy, then validate), except
    // pinning here only fills unambiguous matches: publish's
    // auto_pin aborts on the first unknown/ambiguous handler, which
    // would hide every other validation error from the editor.
    // Unknown handlers then surface as `unknown_handler` and
    // ambiguous ones as `handler_pin_required`, both with spans.
    let current = crate::handler_registry::current_registered(&st, &owner_id).await?;
    let mut pinned = compiled.definition.clone();
    for t in &mut pinned.transitions {
        if t.handler_pin.is_some()
            || raxor_workflow::template::lookup_handler(&t.handler_key, t.handler_schema_version)
                .is_some()
        {
            continue;
        }
        let pins: Vec<_> = current
            .iter()
            .filter(|h| {
                h.spec.handler_key == t.handler_key
                    && h.spec.schema_version == t.handler_schema_version
            })
            .filter_map(|h| h.pin.clone())
            .collect();
        if let [pin] = pins.as_slice() {
            t.handler_pin = Some(pin.clone());
        }
    }
    if let Err(errors) = validate_template_with_handlers(&pinned, &current) {
        for e in errors {
            let key = transition_at_path(&compiled.definition, &e.path);
            let (line, col) = span_of(key);
            let mut d = diagnostic(line, col, "error", &e.code, e.message);
            if let Some(k) = key {
                d["transitions"] = json!([k]);
            }
            d["path"] = json!(e.path);
            diagnostics.push(d);
        }
    }

    let report =
        raxor_workflow::analysis::analyze_template_with_handlers(&compiled.definition, &current);
    for f in &report.findings {
        let severity = match f.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Info => "info",
        };
        let (line, col) = span_of(f.transitions.first().map(|s| s.as_str()));
        let mut d = diagnostic(line, col, severity, &f.code, f.message.clone());
        if !f.transitions.is_empty() {
            d["transitions"] = json!(f.transitions);
        }
        if !f.places.is_empty() {
            d["places"] = json!(f.places);
        }
        diagnostics.push(d);
    }
    // Validation and analysis overlap (e.g. unknown_handler is a
    // validation error and an analysis warning at the same span):
    // keep one diagnostic per (code, line, col, transitions), the
    // highest severity, so the editor does not show duplicates.
    let rank = |d: &Value| match d["severity"].as_str() {
        Some("error") => 0,
        Some("warning") => 1,
        _ => 2,
    };
    diagnostics.sort_by_key(|d| {
        (
            d["line"].as_u64().unwrap_or(1),
            d["col"].as_u64().unwrap_or(1),
            rank(d),
        )
    });
    let mut seen = std::collections::HashSet::new();
    diagnostics.retain(|d| {
        seen.insert(format!(
            "{}:{}:{}:{}",
            d["code"].as_str().unwrap_or_default(),
            d["line"].as_u64().unwrap_or(1),
            d["col"].as_u64().unwrap_or(1),
            d.get("transitions")
                .map(|t| t.to_string())
                .unwrap_or_default()
        ))
    });
    let ok = !diagnostics
        .iter()
        .any(|d| d["severity"].as_str() == Some("error"));
    Ok(Json(json!({
        "ok": ok,
        "diagnostics": diagnostics,
        "name": compiled.name,
        "definition": serde_json::to_value(&compiled.definition).unwrap_or_default(),
        "contracts": serde_json::to_value(&compiled.contracts).unwrap_or_default(),
        "source_spans": compiled.source_spans.iter()
            .map(|(k, l, c)| json!({"transition": k, "line": l, "col": c}))
            .collect::<Vec<_>>(),
        "analysis": serde_json::to_value(&report).unwrap_or_default(),
    }))
    .into_response())
}

/// DSL identifier for a template name; reports whether it changed.
fn dsl_name(raw: &str) -> (String, bool) {
    let mut out: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if out.is_empty() || out.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        out = format!("wf_{out}");
    }
    let changed = out != raw;
    (out, changed)
}

pub async fn decompile_dsl(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let _owner_id = owner(&identity)?;
    let definition = body
        .get("definition")
        .ok_or_else(|| err(StatusCode::BAD_REQUEST, "definition is required"))?;
    if definition.to_string().len() > MAX_TEMPLATE_BYTES {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!("definition exceeds {MAX_TEMPLATE_BYTES} bytes"),
        ));
    }
    let def: TemplateDefinition = serde_json::from_value(definition.clone()).map_err(|e| {
        err(
            StatusCode::BAD_REQUEST,
            format!("definition does not match the typed schema: {e}"),
        )
    })?;
    let contracts: Vec<TransitionContract> = match body.get("contracts") {
        None | Some(Value::Null) => Vec::new(),
        Some(v) => serde_json::from_value(v.clone()).map_err(|e| {
            err(
                StatusCode::BAD_REQUEST,
                format!("contracts do not match the typed schema: {e}"),
            )
        })?,
    };
    let raw_name = body.get("name").and_then(|v| v.as_str()).unwrap_or("");
    let (name, name_changed) = dsl_name(raw_name);
    let mut lossy: Vec<String> = Vec::new();
    if name_changed {
        lossy.push(format!(
            "workflow name {raw_name:?} is not a DSL identifier; shown as {name:?}"
        ));
    }
    if def.resource_policy.is_some() {
        lossy.push(
            "resource_policy is not representable in DSL v1 (kept as a comment; \
             recompiling drops it)"
                .into(),
        );
    }
    for t in &def.transitions {
        if t.resources.is_some() {
            lossy.push(format!(
                "transition {} resources are not representable in DSL v1 \
                 (kept as a comment; recompiling drops them)",
                t.key
            ));
        }
    }
    Ok(Json(json!({
        "source": decompile(&name, &def, &contracts),
        "name": name,
        "lossy": lossy,
    }))
    .into_response())
}
