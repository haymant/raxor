//! Typed data-part producer contract (WAVES B8 citations, C3
//! generative UI). Producers are agents/tools, never RAXOR itself:
//! an ACP agent emits a `raxor_data_part` session/update
//! (`{sessionUpdate:"raxor_data_part", name, data}`), or a tool
//! attaches the payload under `_meta` on its tool_call/tool_call_update
//! (`_meta: {"raxor.sources": {...}}`). The bridge validates against
//! the static allowlist below; a valid part becomes an AG-UI CUSTOM
//! event + a persisted `{type:"data", name, data}` message part, an
//! unknown/malformed/oversize part degrades to state-only
//! (`/acp/lastUpdate`) and never renders. RAXOR does not fabricate
//! citations or chart data — it only validates and renders what a
//! producer sent.
use serde_json::{json, Value};

pub const SOURCES_PART: &str = "raxor.sources";
pub const GENERATIVE_PART: &str = "raxor.generative";

/// Serialized-size cap for any single data part.
pub const MAX_PART_BYTES: usize = 32 * 1024;
const MAX_SOURCES: usize = 32;

fn check_len(field: &str, value: &str, max: usize) -> Result<(), String> {
    if value.chars().count() > max {
        return Err(format!("{field} exceeds {max} chars"));
    }
    Ok(())
}

fn opt_string(
    obj: &serde_json::Map<String, Value>,
    field: &str,
    max: usize,
) -> Result<Option<String>, String> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let s = s.trim();
            if s.is_empty() {
                return Ok(None);
            }
            check_len(field, s, max)?;
            Ok(Some(s.to_string()))
        }
        Some(_) => Err(format!("{field} must be a string")),
    }
}

/// B8 `raxor.sources` v1: `{version?:1, sources:[{id?, title, url?,
/// publisher?, snippet?, publishedAt?}]}`. Inline citations in the
/// assistant text reference sources by 1-based position (`[1]`,
/// `[2]`, …); `id` is the producer's own stable key. Only http(s)
/// URLs survive — a `javascript:`/`data:` URL makes the whole part
/// malformed (state-only), it is never rendered as a link. Unknown
/// fields are stripped by normalization.
pub fn validate_sources(data: &Value) -> Result<Value, String> {
    if data.to_string().len() > MAX_PART_BYTES {
        return Err("raxor.sources part oversize".into());
    }
    let obj = data
        .as_object()
        .ok_or("raxor.sources data must be an object")?;
    if let Some(v) = obj.get("version") {
        if v.as_i64() != Some(1) {
            return Err("raxor.sources version must be 1".into());
        }
    }
    let raw = obj
        .get("sources")
        .and_then(Value::as_array)
        .ok_or("raxor.sources.sources must be an array")?;
    if raw.is_empty() || raw.len() > MAX_SOURCES {
        return Err(format!("raxor.sources needs 1..={MAX_SOURCES} sources"));
    }
    let mut seen_ids: Vec<String> = Vec::new();
    let mut sources = Vec::new();
    for (i, entry) in raw.iter().enumerate() {
        let entry = entry.as_object().ok_or("each source must be an object")?;
        let title =
            opt_string(entry, "title", 300)?.ok_or("each source needs a non-empty title")?;
        let url = opt_string(entry, "url", 2048)?;
        if let Some(url) = &url {
            let ok = (url.starts_with("https://") || url.starts_with("http://"))
                && !url.chars().any(char::is_whitespace);
            if !ok {
                return Err("source url must be http(s)".into());
            }
        }
        let id = opt_string(entry, "id", 128)?.unwrap_or_else(|| (i + 1).to_string());
        if seen_ids.contains(&id) {
            return Err(format!("duplicate source id {id:?}"));
        }
        seen_ids.push(id.clone());
        let mut source = json!({"id": id, "title": title});
        if let Some(url) = url {
            source["url"] = json!(url);
        }
        if let Some(publisher) = opt_string(entry, "publisher", 200)? {
            source["publisher"] = json!(publisher);
        }
        if let Some(snippet) = opt_string(entry, "snippet", 1000)? {
            source["snippet"] = json!(snippet);
        }
        if let Some(published) = opt_string(entry, "publishedAt", 64)? {
            source["publishedAt"] = json!(published);
        }
        sources.push(source);
    }
    Ok(json!({"version": 1, "sources": sources}))
}

fn scalar(value: &Value, max_chars: usize) -> Result<Value, String> {
    match value {
        Value::Null | Value::Bool(_) => Ok(value.clone()),
        Value::Number(n) => {
            if n.as_f64().is_some_and(f64::is_finite) {
                Ok(value.clone())
            } else {
                Err("non-finite number".into())
            }
        }
        Value::String(text) => {
            check_len("cell", text, max_chars)?;
            Ok(value.clone())
        }
        _ => Err("value must be a scalar (string/number/bool/null)".into()),
    }
}

/// C3 `raxor.generative` v1: static allowlist only — `table`,
/// `spec-sheet`, `bar-chart`. No arbitrary component names, no HTML
/// (strings render as text), size-capped (part ≤32KiB, bounded
/// rows/columns/entries/series). Unknown kinds and oversize payloads
/// are rejected and degrade to state-only in the bridge.
pub fn validate_generative(data: &Value) -> Result<Value, String> {
    if data.to_string().len() > MAX_PART_BYTES {
        return Err("raxor.generative part oversize".into());
    }
    let obj = data
        .as_object()
        .ok_or("raxor.generative data must be an object")?;
    if let Some(v) = obj.get("version") {
        if v.as_i64() != Some(1) {
            return Err("raxor.generative version must be 1".into());
        }
    }
    let kind = obj
        .get("kind")
        .and_then(Value::as_str)
        .ok_or("raxor.generative kind required")?;
    let title = opt_string(obj, "title", 200)?;
    let mut out = json!({"version": 1, "kind": kind});
    if let Some(title) = title {
        out["title"] = json!(title);
    }
    match kind {
        "table" => {
            let columns = obj
                .get("columns")
                .and_then(Value::as_array)
                .ok_or("table.columns must be an array")?;
            if columns.is_empty() || columns.len() > 12 {
                return Err("table needs 1..=12 columns".into());
            }
            let mut cols = Vec::new();
            for col in columns {
                let col = col.as_str().ok_or("table columns must be strings")?;
                check_len("column", col, 64)?;
                cols.push(json!(col));
            }
            let rows = obj
                .get("rows")
                .and_then(Value::as_array)
                .ok_or("table.rows must be an array")?;
            if rows.len() > 100 {
                return Err("table needs at most 100 rows".into());
            }
            let mut out_rows = Vec::new();
            for row in rows {
                let row = row.as_array().ok_or("table rows must be arrays")?;
                if row.len() != cols.len() {
                    return Err("table row width must match columns".into());
                }
                let mut cells = Vec::new();
                for cell in row {
                    cells.push(scalar(cell, 500)?);
                }
                out_rows.push(Value::Array(cells));
            }
            out["columns"] = Value::Array(cols);
            out["rows"] = Value::Array(out_rows);
        }
        "spec-sheet" => {
            let entries = obj
                .get("entries")
                .and_then(Value::as_array)
                .ok_or("spec-sheet.entries must be an array")?;
            if entries.is_empty() || entries.len() > 64 {
                return Err("spec-sheet needs 1..=64 entries".into());
            }
            let mut out_entries = Vec::new();
            for entry in entries {
                let entry = entry
                    .as_object()
                    .ok_or("spec-sheet entries must be objects")?;
                let label =
                    opt_string(entry, "label", 128)?.ok_or("spec-sheet entry needs a label")?;
                let value = entry.get("value").ok_or("spec-sheet entry needs a value")?;
                out_entries.push(json!({"label": label,
                    "value": scalar(value, 1000)?}));
            }
            out["entries"] = Value::Array(out_entries);
        }
        "bar-chart" => {
            let series = obj
                .get("series")
                .and_then(Value::as_array)
                .ok_or("bar-chart.series must be an array")?;
            if series.is_empty() || series.len() > 64 {
                return Err("bar-chart needs 1..=64 points".into());
            }
            let mut points = Vec::new();
            for point in series {
                let point = point
                    .as_object()
                    .ok_or("bar-chart points must be objects")?;
                let label =
                    opt_string(point, "label", 128)?.ok_or("bar-chart point needs a label")?;
                let value = point
                    .get("value")
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite())
                    .ok_or("bar-chart point value must be a finite number")?;
                points.push(json!({"label": label, "value": value}));
            }
            out["series"] = Value::Array(points);
            if let Some(unit) = opt_string(obj, "unit", 32)? {
                out["unit"] = json!(unit);
            }
        }
        other => {
            return Err(format!(
                "unknown generative kind {other:?} (allowlist: table, spec-sheet, bar-chart)"
            ));
        }
    }
    Ok(out)
}

/// Validate one allowlisted data part; unknown names are rejected
/// (the bridge degrades them to state-only).
pub fn validate_data_part(name: &str, data: &Value) -> Result<Value, String> {
    match name {
        SOURCES_PART => validate_sources(data),
        GENERATIVE_PART => validate_generative(data),
        other => Err(format!("unknown data part {other:?}")),
    }
}

/// Producer payloads carried by one ACP session/update: the dedicated
/// `raxor_data_part` variant (agent producer) and/or `_meta` entries
/// keyed by part name (tool producer, e.g. on tool_call_update).
/// Returns (name, data) pairs in emission order; validation is the
/// caller's job so malformed payloads degrade uniformly.
pub fn extract_data_parts(upd: &Value) -> Vec<(String, Value)> {
    let mut parts = Vec::new();
    if upd["sessionUpdate"] == "raxor_data_part" {
        if let Some(name) = upd["name"].as_str().filter(|n| !n.is_empty()) {
            parts.push((name.to_string(), upd["data"].clone()));
        }
    }
    if let Some(meta) = upd["_meta"].as_object() {
        for (name, data) in meta {
            if name.starts_with("raxor.") {
                parts.push((name.clone(), data.clone()));
            }
        }
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_valid_normalizes_and_strips_unknown_fields() {
        let out = validate_sources(&json!({"sources": [
            {"title": "Spec", "url": "https://example.com/spec",
             "publisher": "Example", "evil": "<script>"},
            {"id": "rfc", "title": "RFC 9110"}]}))
        .unwrap();
        assert_eq!(out["version"], 1);
        assert_eq!(out["sources"][0]["id"], "1");
        assert_eq!(out["sources"][0]["publisher"], "Example");
        assert!(out["sources"][0].get("evil").is_none());
        assert_eq!(out["sources"][1]["id"], "rfc");
    }

    #[test]
    fn sources_malformed_rejected() {
        for bad in [
            json!([]),
            json!({"version": 2, "sources": [{"title": "x"}]}),
            json!({"sources": []}),
            json!({"sources": [{"url": "https://example.com"}]}),
            json!({"sources": [{"title": "x", "url": "javascript:alert(1)"}]}),
            json!({"sources": [{"title": "x", "url": "data:text/html,hi"}]}),
            json!({"sources": [{"id": "a", "title": "x"}, {"id": "a", "title": "y"}]}),
            json!({"sources": [{"title": "x".repeat(301)}]}),
        ] {
            assert!(validate_sources(&bad).is_err(), "{bad}");
        }
        let many: Vec<Value> = (0..33).map(|i| json!({"title": format!("s{i}")})).collect();
        assert!(validate_sources(&json!({"sources": many})).is_err());
        let huge = json!({"sources": [{"title": "x", "snippet": "y".repeat(40_000)}]});
        assert!(validate_sources(&huge).is_err());
    }

    #[test]
    fn generative_allowlist_valid_kinds() {
        let chart = validate_generative(&json!({"version": 1,
            "kind": "bar-chart", "title": "Runs", "unit": "count",
            "series": [{"label": "Mon", "value": 3},
                       {"label": "Tue", "value": 7.5}],
            "html": "<script>alert(1)</script>"}))
        .unwrap();
        assert_eq!(chart["kind"], "bar-chart");
        assert_eq!(chart["series"][1]["value"], 7.5);
        assert!(chart.get("html").is_none(), "unknown fields stripped");
        let table = validate_generative(&json!({"kind": "table",
            "columns": ["Name", "Score"],
            "rows": [["alpha", 1], ["beta", null]]}))
        .unwrap();
        assert_eq!(table["rows"][0][1], 1);
        let spec = validate_generative(&json!({"kind": "spec-sheet",
            "entries": [{"label": "Model", "value": "fake-1"},
                        {"label": "Streaming", "value": true}]}))
        .unwrap();
        assert_eq!(spec["entries"][0]["value"], "fake-1");
    }

    #[test]
    fn generative_rejects_unknown_oversize_and_html_components() {
        for bad in [
            // Arbitrary component / unknown kind: not on the allowlist.
            json!({"kind": "pie-chart", "series": [{"label": "a", "value": 1}]}),
            json!({"kind": "custom-html", "html": "<b>x</b>"}),
            json!({"kind": "iframe", "src": "https://evil.example"}),
            json!({"version": 2, "kind": "table", "columns": ["a"], "rows": []}),
            json!({"kind": "table", "columns": ["a", "b"], "rows": [["only-one"]]}),
            json!({"kind": "table", "columns": ["a"],
                   "rows": [[{"nested": "object"}]]}),
            json!({"kind": "bar-chart", "series": []}),
            json!({"kind": "bar-chart",
                   "series": [{"label": "a", "value": "lots"}]}),
            json!({"kind": "spec-sheet", "entries": [{"value": 1}]}),
        ] {
            assert!(validate_generative(&bad).is_err(), "{bad}");
        }
        // Oversize: row cap, series cap, and serialized byte cap.
        let rows: Vec<Value> = (0..101).map(|i| json!([i])).collect();
        assert!(
            validate_generative(&json!({"kind": "table", "columns": ["n"], "rows": rows})).is_err()
        );
        let series: Vec<Value> = (0..65)
            .map(|i| json!({"label": format!("p{i}"), "value": i}))
            .collect();
        assert!(validate_generative(&json!({"kind": "bar-chart", "series": series})).is_err());
        let huge = json!({"kind": "spec-sheet", "entries": [
            {"label": "x", "value": "y".repeat(40_000)}]});
        assert!(validate_generative(&huge).is_err());
    }

    #[test]
    fn unknown_part_and_extraction() {
        assert!(validate_data_part("raxor.nope", &json!({})).is_err());
        assert!(validate_data_part("table", &json!({})).is_err());
        let upd = json!({"sessionUpdate": "tool_call_update", "toolCallId": "tc-1",
            "_meta": {"raxor.sources": {"sources": [{"title": "x"}]},
                      "other.ns": {"ignored": true}}});
        let parts = extract_data_parts(&upd);
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].0, "raxor.sources");
        let upd = json!({"sessionUpdate": "raxor_data_part",
            "name": "raxor.sources", "data": {"sources": [{"title": "x"}]}});
        assert_eq!(extract_data_parts(&upd).len(), 1);
        assert!(extract_data_parts(&json!({"sessionUpdate": "plan"})).is_empty());
    }
}
