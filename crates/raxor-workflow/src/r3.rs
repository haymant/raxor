//! RSI R3 pure logic (docs/RSI-VISION.md R3): definition diff for
//! convert-against-existing enhancement proposals, recurring
//! tool/handler sequence mining with frequency/success stats, and
//! heredoc/inline script adaptation to the script-handler
//! stdin-envelope / JSON-stdout contract. Pure: persistence, git,
//! process execution and publish gates live in `raxor-server`.
//!
//! Invariants carried from the vision: mined patterns and adapted
//! scripts are proposals/drafts only — nothing here publishes,
//! commits, or pins anything.
use crate::template::{canonical_json, sha256_hex};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

pub const DIFF_SCHEMA: &str = "raxor.workflow-definition-diff.v1";
pub const PATTERN_SCHEMA: &str = "raxor.workflow-pattern.v1";
pub const ADAPTATION_SCHEMA: &str = "raxor.script-handler-adaptation.v1";

// ---------- (a) definition diff ----------

fn by_key<'a>(def: &'a Value, field: &str) -> BTreeMap<String, &'a Value> {
    def[field]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|i| {
                    i["key"]
                        .as_str()
                        .or_else(|| i["name"].as_str())
                        .map(|k| (k.to_string(), i))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn field_changes(old: &Value, new: &Value) -> Vec<Value> {
    let mut keys: BTreeSet<&str> = BTreeSet::new();
    if let Some(o) = old.as_object() {
        keys.extend(o.keys().map(|k| k.as_str()));
    }
    if let Some(o) = new.as_object() {
        keys.extend(o.keys().map(|k| k.as_str()));
    }
    keys.into_iter()
        .filter(|k| canonical_json(&old[*k]) != canonical_json(&new[*k]))
        .map(|k| json!({"field": k, "before": old[k], "after": new[k]}))
        .collect()
}

fn section_diff(old: &Value, new: &Value, field: &str, key_name: &str) -> (Vec<Value>, usize) {
    let (o, n) = (by_key(old, field), by_key(new, field));
    let mut out = Vec::new();
    for (k, v) in &n {
        match o.get(k) {
            None => out.push(json!({key_name: k, "change": "added", "after": v})),
            Some(prev) if canonical_json(prev) != canonical_json(v) => out.push(json!({
                key_name: k, "change": "modified",
                "fields": field_changes(prev, v),
                "before": prev, "after": v,
            })),
            _ => {}
        }
    }
    for (k, v) in &o {
        if !n.contains_key(k) {
            out.push(json!({key_name: k, "change": "removed", "before": v}));
        }
    }
    let count = out.len();
    (out, count)
}

fn arc_set(def: &Value) -> BTreeSet<String> {
    def["arcs"]
        .as_array()
        .map(|arcs| arcs.iter().map(canonical_json).collect())
        .unwrap_or_default()
}

/// Structural diff of two template definitions (JSON form), for an
/// enhancement proposal: what a new conversion would change in an
/// existing workflow. `identical` is canonical-JSON equality of the
/// whole definition; per-section entries name added/removed/
/// modified transitions (with field-level before/after), places,
/// params, and arc additions/removals. Handler changes are called
/// out separately because they change what actually executes.
pub fn definition_diff(old: &Value, new: &Value) -> Value {
    let (transitions, t_count) = section_diff(old, new, "transitions", "transition_key");
    let (places, p_count) = section_diff(old, new, "places", "place_key");
    let (params, pa_count) = section_diff(old, new, "params", "param");
    let (old_arcs, new_arcs) = (arc_set(old), arc_set(new));
    let arcs_added: Vec<Value> = new_arcs
        .difference(&old_arcs)
        .filter_map(|a| serde_json::from_str(a).ok())
        .collect();
    let arcs_removed: Vec<Value> = old_arcs
        .difference(&new_arcs)
        .filter_map(|a| serde_json::from_str(a).ok())
        .collect();
    let handler_changes: Vec<Value> = transitions
        .iter()
        .filter(|t| {
            t["change"] == "modified"
                && t["fields"]
                    .as_array()
                    .is_some_and(|fs| fs.iter().any(|f| f["field"] == "handler_key"))
        })
        .map(|t| {
            json!({
                "transition_key": t["transition_key"],
                "before": t["before"]["handler_key"],
                "after": t["after"]["handler_key"],
            })
        })
        .collect();
    let identical = canonical_json(old) == canonical_json(new);
    let summary = if identical {
        "identical to the current published revision; no enhancement".to_string()
    } else {
        format!(
            "{t_count} transition change(s), {p_count} place change(s), \
             {pa_count} param change(s), {} arc(s) added, {} removed, \
             {} handler change(s)",
            arcs_added.len(),
            arcs_removed.len(),
            handler_changes.len()
        )
    };
    json!({
        "schema_version": DIFF_SCHEMA,
        "identical": identical,
        "old_definition_hash": sha256_hex(canonical_json(old).as_bytes()),
        "new_definition_hash": sha256_hex(canonical_json(new).as_bytes()),
        "summary": summary,
        "counts": {
            "transitions": t_count, "places": p_count, "params": pa_count,
            "arcs_added": arcs_added.len(), "arcs_removed": arcs_removed.len(),
            "handler_changes": handler_changes.len(),
        },
        "transitions": transitions,
        "places": places,
        "params": params,
        "arcs_added": arcs_added,
        "arcs_removed": arcs_removed,
        "handler_changes": handler_changes,
        "bounds_changed": canonical_json(&old["bounds"]) != canonical_json(&new["bounds"]),
    })
}

// ---------- (b) pattern mining ----------

/// One step in a mined sequence: a tool name (conversation) or a
/// handler key (workflow run), with its observed outcome when known.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SequenceStep {
    pub name: String,
    /// `Some(true)` completed, `Some(false)` errored/failed,
    /// `None` outcome not recorded.
    #[serde(default)]
    pub success: Option<bool>,
}

/// One ordered sequence from one source (a conversation's tool
/// calls in order, or a run's transition executions in order).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SequenceSource {
    /// `conversation` | `workflow_run`
    pub source_kind: String,
    pub source_id: String,
    #[serde(default)]
    pub conversation_id: Option<String>,
    pub steps: Vec<SequenceStep>,
}

#[derive(Default)]
struct PatternStats {
    occurrences: usize,
    sources: HashSet<usize>,
    conversations: HashSet<String>,
    runs: HashSet<String>,
    successes: usize,
    failures: usize,
    unknowns: usize,
    examples: Vec<Value>,
}

/// Mine recurring contiguous subsequences (length `min_len..=max_len`)
/// across sources. A pattern is reported when it occurs at least
/// `min_frequency` times; sub-patterns fully contained in a longer
/// reported pattern with the same occurrence count are suppressed
/// (the longer one is the candidate). Stats: occurrences, distinct
/// sources/conversations/runs, and per-step success/failure/unknown
/// counts with a success rate over known outcomes. Deterministic
/// order: occurrences desc, length desc, sequence asc.
pub fn mine_patterns(
    sources: &[SequenceSource],
    min_frequency: usize,
    min_len: usize,
    max_len: usize,
) -> Vec<Value> {
    let min_len = min_len.max(2);
    let max_len = max_len.max(min_len).min(8);
    let min_frequency = min_frequency.max(2);
    let mut stats: HashMap<Vec<String>, PatternStats> = HashMap::new();
    for (src_idx, source) in sources.iter().enumerate() {
        let names: Vec<&str> = source.steps.iter().map(|s| s.name.as_str()).collect();
        for len in min_len..=max_len {
            if names.len() < len {
                break;
            }
            for start in 0..=(names.len() - len) {
                let seq: Vec<String> = names[start..start + len]
                    .iter()
                    .map(|s| s.to_string())
                    .collect();
                let entry = stats.entry(seq).or_default();
                entry.occurrences += 1;
                entry.sources.insert(src_idx);
                match source.source_kind.as_str() {
                    "workflow_run" => {
                        entry.runs.insert(source.source_id.clone());
                    }
                    _ => {
                        entry.conversations.insert(source.source_id.clone());
                    }
                }
                if let Some(conv) = &source.conversation_id {
                    entry.conversations.insert(conv.clone());
                }
                for step in &source.steps[start..start + len] {
                    match step.success {
                        Some(true) => entry.successes += 1,
                        Some(false) => entry.failures += 1,
                        None => entry.unknowns += 1,
                    }
                }
                if entry.examples.len() < 5
                    && !entry
                        .examples
                        .iter()
                        .any(|e| e["source_id"] == source.source_id)
                {
                    entry.examples.push(json!({
                        "source_kind": source.source_kind,
                        "source_id": source.source_id,
                        "conversation_id": source.conversation_id,
                        "start_index": start,
                    }));
                }
            }
        }
    }
    let mut kept: Vec<(Vec<String>, PatternStats)> = stats
        .into_iter()
        .filter(|(_, s)| s.occurrences >= min_frequency)
        .collect();
    // Suppress a pattern when a longer kept pattern contains it
    // contiguously with the same occurrence count (no extra signal).
    let all: Vec<(Vec<String>, usize)> = kept
        .iter()
        .map(|(seq, s)| (seq.clone(), s.occurrences))
        .collect();
    kept.retain(|(seq, s)| {
        !all.iter().any(|(other, occ)| {
            other.len() > seq.len()
                && *occ == s.occurrences
                && other.windows(seq.len()).any(|w| w == seq.as_slice())
        })
    });
    kept.sort_by(|a, b| {
        b.1.occurrences
            .cmp(&a.1.occurrences)
            .then(b.0.len().cmp(&a.0.len()))
            .then(a.0.cmp(&b.0))
    });
    kept.into_iter()
        .take(100)
        .map(|(seq, s)| {
            let known = s.successes + s.failures;
            json!({
                "schema_version": PATTERN_SCHEMA,
                "sequence": seq,
                "length": seq.len(),
                "occurrences": s.occurrences,
                "distinct_sources": s.sources.len(),
                "conversations": s.conversations.len(),
                "workflow_runs": s.runs.len(),
                "step_outcomes": {
                    "successes": s.successes, "failures": s.failures,
                    "unknowns": s.unknowns,
                    "success_rate": if known > 0 {
                        json!((s.successes as f64 / known as f64 * 1000.0).round() / 1000.0)
                    } else { Value::Null },
                },
                "examples": s.examples,
                "fingerprint": sha256_hex(canonical_json(&json!(seq)).as_bytes()),
            })
        })
        .collect()
}

/// Synthesize a reviewable template definition from a mined
/// sequence: one `raxor.agent_task` transition per step (a mined
/// tool name is never assumed safe to replay deterministically —
/// same rule as conversion), chained start -> ... -> done, with a
/// `prompt` param. Publishing still goes through proposal review;
/// nothing here auto-publishes.
pub fn pattern_definition(sequence: &[String], profile_id: Option<&str>) -> Value {
    let profile = profile_id.unwrap_or("default");
    let mut places = vec![json!({"key": "start", "is_start": true})];
    let mut transitions = Vec::new();
    let mut arcs = Vec::new();
    let mut prev = "start".to_string();
    for (i, step) in sequence.iter().enumerate() {
        let key = format!("step_{}", i + 1);
        let place = format!("after_{}", i + 1);
        places.push(json!({"key": place}));
        transitions.push(json!({
            "key": key,
            "label": format!("Step {}: {}", i + 1, step.chars().take(40).collect::<String>()),
            "handler_key": "raxor.agent_task",
            "args": {
                "profile_id": profile,
                "instruction": format!(
                    "Perform the '{step}' step of the mined recurring \
                     sequence ({}), using the prompt parameter and the \
                     previous step's output. Report the result of this \
                     step only.",
                    sequence.join(" -> ")),
            },
        }));
        arcs.push(json!({"from": prev, "to": key}));
        arcs.push(json!({"from": key, "to": place}));
        prev = place;
    }
    places.push(json!({"key": "done", "is_end": true}));
    arcs.push(json!({"from": prev, "to": "done"}));
    // The final place before done needs a transition into done;
    // route via a pure map so the net is executable end to end.
    transitions.push(json!({
        "key": "final_answer",
        "label": "Final answer",
        "handler_key": "builtin.map",
        "args": {"set": {"mined_sequence": sequence}},
    }));
    // Rewire: prev -> final_answer -> done (drop the direct arc).
    arcs.pop();
    arcs.push(json!({"from": prev, "to": "final_answer"}));
    arcs.push(json!({"from": "final_answer", "to": "done"}));
    json!({
        "schema_version": "raxor.workflow-template.v1",
        "params": [{
            "name": "prompt", "type": "string", "required": true,
            "description": "Task prompt for the mined sequence",
        }],
        "places": places,
        "transitions": transitions,
        "arcs": arcs,
    })
}

// ---------- (d) script adaptation ----------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdaptedScript {
    pub language: String,
    pub source: String,
    /// True when the original already spoke the envelope contract
    /// and was carried unchanged.
    pub already_contract: bool,
    pub notes: Vec<String>,
}

fn already_contract(language: &str, source: &str) -> bool {
    let s = source;
    match language {
        "python" => {
            (s.contains("json.load(sys.stdin)") || s.contains("sys.stdin.read"))
                && (s.contains("json.dumps") || s.contains("json.dump("))
        }
        "typescript" => {
            (s.contains("readFileSync(0") || s.contains("process.stdin"))
                && s.contains("JSON.parse")
                && s.contains("JSON.stringify")
        }
        "bash" => s.contains("cat") && (s.contains("json") || s.contains("jq")),
        _ => false,
    }
}

/// Adapt a recovered heredoc/inline script to the handler contract:
/// envelope JSON on stdin (`{input, args, params, inputs, context}`),
/// one JSON object on stdout. The original body runs with the
/// envelope exposed (`raxor_input`/`raxor_args`/`raxor_params` in
/// python, `RAXOR_INPUT_JSON`/`RAXOR_TEXT` env in bash,
/// `globalThis.raxorInput` etc. in node), its stdout captured, and
/// the wrapper emits `{"text": <captured stdout>, ...}` plus a
/// parsed `json` field when the captured output is a JSON value and
/// a `result` field when the script sets one (python). Scripts
/// already speaking the contract pass through unchanged. This is a
/// draft for review — adaptation never commits or pins.
pub fn adapt_script(language: &str, source: &str) -> Result<AdaptedScript, String> {
    if !matches!(language, "python" | "typescript" | "bash") {
        return Err(format!(
            "language must be python|typescript|bash, got {language}"
        ));
    }
    if source.trim().is_empty() {
        return Err("script source is empty".into());
    }
    if already_contract(language, source) {
        return Ok(AdaptedScript {
            language: language.into(),
            source: source.to_string(),
            already_contract: true,
            notes: vec!["source already reads the stdin envelope and writes JSON; \
                 carried unchanged"
                .into()],
        });
    }
    let (wrapped, notes): (String, Vec<String>) = match language {
        "python" => (
            adapt_python(source),
            vec![
                "envelope exposed as raxor_envelope/raxor_input/raxor_args/raxor_params".into(),
                "sys.stdin is input.text/input.stdin when provided, else empty".into(),
                "captured stdout is returned as {\"text\": ...}; a JSON stdout also \
             lands in \"json\", a module-level `result` in \"result\""
                    .into(),
            ],
        ),
        "bash" => (
            adapt_bash(source),
            vec![
                "envelope exposed as $RAXOR_ENVELOPE_JSON / $RAXOR_INPUT_JSON / \
             $RAXOR_TEXT (extracted with python3 when available)"
                    .into(),
                "original stdin is $RAXOR_TEXT; captured stdout is returned as \
             {\"text\": ...} with the exit code in \"exit_code\""
                    .into(),
            ],
        ),
        _ => (
            adapt_typescript(source),
            vec![
                "envelope exposed as globalThis.raxorEnvelope/raxorInput/raxorArgs/raxorParams"
                    .into(),
                "console.log output is captured into {\"text\": ...}; top-level \
             import/export in the original will not run under the wrapper \
             and must be converted by hand"
                    .into(),
            ],
        ),
    };
    Ok(AdaptedScript {
        language: language.into(),
        source: wrapped,
        already_contract: false,
        notes,
    })
}

fn adapt_python(source: &str) -> String {
    // Embed the original as a JSON string literal (valid python str
    // for the escapes JSON produces, except \uXXXX which python
    // also accepts).
    let literal = serde_json::to_string(source).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"#!/usr/bin/env python3
"""Adapted by RAXOR R3 from a recovered heredoc/inline script.
Contract: envelope JSON on stdin, one JSON object on stdout.
Original source is embedded below and executed with the envelope
exposed; review before committing/pinning."""
import contextlib
import io
import json
import sys

_RAXOR_ORIGINAL = {literal}


def main() -> None:
    raw = sys.stdin.read()
    try:
        envelope = json.loads(raw) if raw.strip() else {{}}
    except json.JSONDecodeError:
        envelope = {{"input": {{"text": raw}}}}
    if not isinstance(envelope, dict):
        envelope = {{"input": envelope}}
    raxor_input = envelope.get("input") or {{}}
    if not isinstance(raxor_input, dict):
        raxor_input = {{"value": raxor_input}}
    namespace = {{
        "__name__": "__main__",
        "raxor_envelope": envelope,
        "raxor_input": raxor_input,
        "raxor_args": envelope.get("args") or {{}},
        "raxor_params": envelope.get("params") or {{}},
    }}
    argv = raxor_input.get("argv")
    if isinstance(argv, list):
        sys.argv = [sys.argv[0]] + [str(a) for a in argv]
    stdin_text = raxor_input.get("stdin", raxor_input.get("text", ""))
    sys.stdin = io.StringIO(stdin_text if isinstance(stdin_text, str) else "")
    captured = io.StringIO()
    error = None
    try:
        with contextlib.redirect_stdout(captured):
            exec(compile(_RAXOR_ORIGINAL, "<adapted-script>", "exec"), namespace)
    except SystemExit as exc:  # script called sys.exit()
        if exc.code not in (None, 0):
            error = f"script exited with code {{exc.code}}"
    except BaseException as exc:  # noqa: BLE001 - reported, not hidden
        error = f"{{type(exc).__name__}}: {{exc}}"
    text = captured.getvalue()
    out = {{"text": text.rstrip("\n")}}
    try:
        out["json"] = json.loads(text)
    except (json.JSONDecodeError, ValueError):
        pass
    if "result" in namespace:
        try:
            json.dumps(namespace["result"])
            out["result"] = namespace["result"]
        except (TypeError, ValueError):
            out["result"] = repr(namespace["result"])
    if error is not None:
        out["error"] = error
        print(json.dumps(out))
        sys.exit(1)
    print(json.dumps(out))


if __name__ == "__main__":
    main()
"#
    )
}

fn adapt_bash(source: &str) -> String {
    // Single-quote the original for a heredoc-free embed: write it
    // via a quoted heredoc with a delimiter that cannot collide.
    let mut delim = "RAXOR_ADAPTED_EOF".to_string();
    while source.contains(&delim) {
        delim.push('_');
    }
    format!(
        r#"#!/usr/bin/env bash
# Adapted by RAXOR R3 from a recovered heredoc/inline script.
# Contract: envelope JSON on stdin, one JSON object on stdout.
# Review before committing/pinning.
set -uo pipefail
RAXOR_ENVELOPE_JSON="$(cat)"
export RAXOR_ENVELOPE_JSON
RAXOR_INPUT_JSON="$RAXOR_ENVELOPE_JSON"
RAXOR_TEXT=""
if command -v python3 >/dev/null 2>&1; then
  RAXOR_INPUT_JSON="$(printf '%s' "$RAXOR_ENVELOPE_JSON" | python3 -c 'import json,sys
try:
    e = json.load(sys.stdin)
    print(json.dumps(e.get("input") or {{}}))
except Exception:
    print("{{}}")')"
  RAXOR_TEXT="$(printf '%s' "$RAXOR_ENVELOPE_JSON" | python3 -c 'import json,sys
try:
    e = json.load(sys.stdin)
    i = e.get("input") or {{}}
    print(i.get("stdin", i.get("text", "")) if isinstance(i, dict) else "")
except Exception:
    print("")')"
fi
export RAXOR_INPUT_JSON RAXOR_TEXT
_raxor_out="$(printf '%s' "$RAXOR_TEXT" | bash -s <<'{delim}'
{source}
{delim}
)"
_raxor_code=$?
if command -v python3 >/dev/null 2>&1; then
  RAXOR_OUT="$_raxor_out" RAXOR_CODE="$_raxor_code" python3 -c 'import json,os
out = {{"text": os.environ.get("RAXOR_OUT", ""), "exit_code": int(os.environ.get("RAXOR_CODE", "0"))}}
try:
    out["json"] = json.loads(out["text"])
except Exception:
    pass
print(json.dumps(out))'
else
  printf '{{"text": %s, "exit_code": %s}}\n' "$(printf '%s' "$_raxor_out" | sed 's/\\/\\\\/g; s/"/\\"/g; s/^/"/; s/$/"/')" "$_raxor_code"
fi
exit "$_raxor_code"
"#
    )
}

fn adapt_typescript(source: &str) -> String {
    let literal = serde_json::to_string(source).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"// Adapted by RAXOR R3 from a recovered inline script.
// Contract: envelope JSON on stdin, one JSON object on stdout.
// Erasable TypeScript only (Node native type stripping).
// Review before committing/pinning.
import {{ readFileSync }} from "node:fs";

const _raxorOriginal: string = {literal};
const _raw: string = readFileSync(0, "utf8");
let _envelope: any = {{}};
try {{ _envelope = _raw.trim() ? JSON.parse(_raw) : {{}}; }}
catch {{ _envelope = {{ input: {{ text: _raw }} }}; }}
const _input: any = (_envelope && typeof _envelope === "object")
  ? (_envelope.input ?? {{}}) : {{}};
(globalThis as any).raxorEnvelope = _envelope;
(globalThis as any).raxorInput = _input;
(globalThis as any).raxorArgs = _envelope.args ?? {{}};
(globalThis as any).raxorParams = _envelope.params ?? {{}};
if (Array.isArray(_input.argv)) {{
  process.argv = [process.argv[0], process.argv[1],
    ..._input.argv.map((a: unknown) => String(a))];
}}
const _lines: string[] = [];
const _origLog = console.log;
console.log = (...args: unknown[]) => {{
  _lines.push(args.map((a) =>
    typeof a === "string" ? a : JSON.stringify(a)).join(" "));
}};
let _error: string | null = null;
try {{
  const _fn = new Function(
    "raxorEnvelope", "raxorInput", "raxorArgs", "raxorParams",
    _raxorOriginal);
  _fn(_envelope, _input, (globalThis as any).raxorArgs,
    (globalThis as any).raxorParams);
}} catch (e: any) {{
  _error = `${{e?.name ?? "Error"}}: ${{e?.message ?? e}}`;
}}
console.log = _origLog;
const _text = _lines.join("\n");
const _out: any = {{ text: _text }};
try {{ _out.json = JSON.parse(_text); }} catch {{ /* not JSON */ }}
if (_error !== null) {{
  _out.error = _error;
  _origLog(JSON.stringify(_out));
  process.exit(1);
}}
_origLog(JSON.stringify(_out));
"#
    )
}

/// Slug for a handler name derived from free text (pattern step,
/// script label): lowercase [a-z0-9-], never empty.
pub fn handler_name_slug(text: &str) -> String {
    let mut slug = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
        if slug.len() >= 48 {
            break;
        }
    }
    let slug = slug.trim_matches('-').to_string();
    if slug.is_empty() || slug.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        format!("adapted-{slug}").trim_end_matches('-').to_string()
    } else {
        slug
    }
}

/// Merge helper for outcome-signal summaries: counts by kind.
pub fn count_by_kind(kinds: &[String]) -> Value {
    let mut map = Map::new();
    for k in kinds {
        let n = map.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
        map.insert(k.clone(), json!(n + 1));
    }
    Value::Object(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def(text: &str, extra: bool) -> Value {
        let mut transitions = vec![json!({
            "key": "map", "handler_key": "builtin.map",
            "args": {"set": {"text": text}},
        })];
        if extra {
            transitions.push(json!({
                "key": "check", "handler_key": "builtin.validate", "args": {},
            }));
        }
        json!({
            "schema_version": "raxor.workflow-template.v1",
            "params": [{"name": "prompt", "type": "string", "required": true}],
            "places": [{"key": "start", "is_start": true},
                       {"key": "done", "is_end": true}],
            "transitions": transitions,
            "arcs": [{"from": "start", "to": "map"}, {"from": "map", "to": "done"}],
        })
    }

    #[test]
    fn diff_identical_and_modified() {
        let same = definition_diff(&def("a", false), &def("a", false));
        assert_eq!(same["identical"], json!(true));
        assert_eq!(same["counts"]["transitions"], json!(0));
        let diff = definition_diff(&def("a", false), &def("b", true));
        assert_eq!(diff["identical"], json!(false));
        let changes: Vec<&str> = diff["transitions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["change"].as_str().unwrap())
            .collect();
        assert!(changes.contains(&"modified") && changes.contains(&"added"));
        let modified = diff["transitions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["change"] == "modified")
            .unwrap()
            .clone();
        assert!(modified["fields"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["field"] == "args"));
    }

    #[test]
    fn diff_handler_change_called_out() {
        let mut new = def("a", false);
        new["transitions"][0]["handler_key"] = json!("builtin.validate");
        let diff = definition_diff(&def("a", false), &new);
        assert_eq!(diff["counts"]["handler_changes"], json!(1));
        assert_eq!(
            diff["handler_changes"][0]["after"],
            json!("builtin.validate")
        );
    }

    fn source(kind: &str, id: &str, steps: &[(&str, Option<bool>)]) -> SequenceSource {
        SequenceSource {
            source_kind: kind.into(),
            source_id: id.into(),
            conversation_id: Some(format!("conv-{id}")),
            steps: steps
                .iter()
                .map(|(n, s)| SequenceStep {
                    name: n.to_string(),
                    success: *s,
                })
                .collect(),
        }
    }

    #[test]
    fn mining_finds_recurring_sequence_with_stats() {
        let sources = vec![
            source(
                "conversation",
                "c1",
                &[
                    ("grep", Some(true)),
                    ("read", Some(true)),
                    ("edit", Some(false)),
                ],
            ),
            source(
                "conversation",
                "c2",
                &[
                    ("grep", Some(true)),
                    ("read", Some(true)),
                    ("edit", Some(true)),
                ],
            ),
            source(
                "workflow_run",
                "r1",
                &[
                    ("grep", Some(true)),
                    ("read", Some(false)),
                    ("edit", Some(true)),
                ],
            ),
            source("conversation", "c3", &[("ls", Some(true))]),
        ];
        let patterns = mine_patterns(&sources, 2, 2, 4);
        assert_eq!(patterns.len(), 1, "{patterns:?}");
        let p = &patterns[0];
        assert_eq!(p["sequence"], json!(["grep", "read", "edit"]));
        assert_eq!(p["occurrences"], json!(3));
        assert_eq!(p["distinct_sources"], json!(3));
        assert_eq!(p["workflow_runs"], json!(1));
        assert_eq!(p["step_outcomes"]["successes"], json!(7));
        assert_eq!(p["step_outcomes"]["failures"], json!(2));
        assert!(p["step_outcomes"]["success_rate"].as_f64().unwrap() > 0.7);
    }

    #[test]
    fn mining_threshold_and_unknown_outcomes() {
        let sources = vec![
            source("conversation", "c1", &[("a", None), ("b", None)]),
            source("conversation", "c2", &[("a", None), ("c", None)]),
        ];
        assert!(mine_patterns(&sources, 2, 2, 3).is_empty());
        let one = mine_patterns(
            &[
                source("conversation", "c1", &[("a", None), ("b", None)]),
                source("conversation", "c2", &[("a", None), ("b", None)]),
            ],
            2,
            2,
            3,
        );
        assert_eq!(one.len(), 1);
        assert_eq!(one[0]["step_outcomes"]["success_rate"], Value::Null);
        assert_eq!(one[0]["step_outcomes"]["unknowns"], json!(4));
    }

    #[test]
    fn pattern_definition_is_a_chain() {
        let def = pattern_definition(&["grep".into(), "read".into()], None);
        let keys: Vec<&str> = def["transitions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["key"].as_str().unwrap())
            .collect();
        assert_eq!(keys, ["step_1", "step_2", "final_answer"]);
        assert_eq!(
            def["transitions"][0]["handler_key"],
            json!("raxor.agent_task")
        );
    }

    #[test]
    fn adapt_python_wraps_and_preserves_original() {
        let adapted = adapt_script(
            "python",
            "print('hello ' + raxor_input.get('name','world'))",
        )
        .unwrap();
        assert!(!adapted.already_contract);
        assert!(adapted.source.contains("raxor_envelope"));
        assert!(adapted.source.contains("hello"));
        let contract = adapt_script(
            "python",
            "import json,sys\ne=json.load(sys.stdin)\nprint(json.dumps({'x':1}))",
        )
        .unwrap();
        assert!(contract.already_contract);
    }

    #[test]
    fn adapt_bash_and_typescript_and_rejects() {
        let bash = adapt_script("bash", "echo \"hi $RAXOR_TEXT\"").unwrap();
        assert!(bash.source.contains("RAXOR_ENVELOPE_JSON"));
        assert!(bash.source.contains("hi $RAXOR_TEXT"));
        let ts = adapt_script("typescript", "console.log('hi ' + raxorInput.name)").unwrap();
        assert!(ts.source.contains("raxorInput"));
        assert!(adapt_script("ruby", "puts 1").is_err());
        assert!(adapt_script("python", "  ").is_err());
    }

    #[test]
    fn slug_is_handler_safe() {
        assert_eq!(handler_name_slug("Read File!"), "read-file");
        assert_eq!(handler_name_slug("123"), "adapted-123");
        assert_eq!(handler_name_slug("!!!"), "adapted");
    }
}
