//! Typed token lake, pure core (RSI-PLAN §5, Wave 4 in this
//! delivery; plan Wave 6). Color sets are the typed-token schemas
//! places name via `color_set`: Source, TranscriptSpan, Claim,
//! Entity, FeatureRow, Artifact. This module is pure: schema
//! definitions, payload validation, tier-guard rules (no
//! laundering), and export rendering (JSONL/CSV/Qlib + manifest).
//! Storage/API/UI live in the server; tokens are append-only
//! there (correction = new token + `supersedes` link).
//!
//! Export format decision: **no Parquet dependency** — exports are
//! JSONL/CSV (labelled as such in the manifest) plus the Qlib
//! `narr` feature frame. Adding a Parquet writer is a later,
//! explicit dependency decision; the manifest shape already
//! carries what a Parquet export would need.

use crate::contracts::ALL_TIERS;
use crate::template::{canonical_json, sha256_hex};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

pub const LAKE_SCHEMA_VERSION: u32 = 1;
/// Text-bearing fields excluded from exports by default
/// (best-effort redaction, never proven clean — RSI-PLAN §0.5).
pub const TEXT_FIELDS: &[&str] = &["quote", "text", "transcript", "body", "title"];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColorSchema {
    pub color: String,
    pub version: u32,
    pub schema: Value,
}

fn schema(required: &[&str], properties: Value) -> Value {
    json!({
        "type": "object",
        "required": required,
        "properties": properties,
        "additionalProperties": true,
    })
}

/// Initial NIP color family (RSI-PLAN §5.2). Versioned; a new
/// feature is a new schema version, not a migration of history.
pub fn color_schemas() -> Vec<ColorSchema> {
    let s = |color: &str, required: &[&str], props: Value| ColorSchema {
        color: color.into(),
        version: LAKE_SCHEMA_VERSION,
        schema: schema(required, props),
    };
    vec![
        s(
            "Source",
            &["source_id", "kind", "uri", "known_at"],
            json!({
                "source_id": {"type": "string"},
                "kind": {"type": "string", "enum": ["podcast", "news", "filing", "meeting", "other"]},
                "uri": {"type": "string"},
                "title": {"type": "string"},
                "published_at": {"type": "string"},
                "known_at": {"type": "string"},
                "content_hash": {"type": "string"},
                "license": {"type": "string"},
                "reconstructed": {"type": "boolean"}
            }),
        ),
        s(
            "TranscriptSpan",
            &["source_id", "span", "text"],
            json!({
                "source_id": {"type": "string"},
                "span": {"type": "array", "items": {"type": "number"}},
                "text": {"type": "string"},
                "speaker": {"type": "string"},
                "asr_engine": {"type": "string"},
                "asr_version": {"type": "string"},
                "known_at": {"type": "string"}
            }),
        ),
        s(
            "Claim",
            &["claim_id", "tier", "known_at"],
            json!({
                "claim_id": {"type": "string"},
                "entity_id": {"type": "string"},
                "direction": {"type": "string", "enum": ["positive", "negative", "neutral", "mixed"]},
                "horizon": {"type": "string"},
                "quote": {"type": "string"},
                "span_ref": {"type": "string"},
                "known_at": {"type": "string"},
                "tier": {"type": "string", "enum": ALL_TIERS},
                "extractor": {"type": "string"},
                "extractor_version": {"type": "string"},
                "confidence": {"type": "number"},
                "reconstructed": {"type": "boolean"}
            }),
        ),
        s(
            "Entity",
            &["entity_id", "kind", "canonical_name"],
            json!({
                "entity_id": {"type": "string"},
                "kind": {"type": "string", "enum": ["company", "person", "topic", "other"]},
                "canonical_name": {"type": "string"},
                "aliases": {"type": "array", "items": {"type": "string"}},
                "ticker": {"type": "string"},
                "resolver_version": {"type": "string"},
                "known_at": {"type": "string"}
            }),
        ),
        s(
            "FeatureRow",
            &["entity_id", "feature", "as_of", "tier"],
            json!({
                "entity_id": {"type": "string"},
                "feature": {"type": "string"},
                "window": {"type": "string"},
                "as_of": {"type": "string"},
                "value": {"type": ["number", "string", "boolean", "null"]},
                "absence_flags": {"type": "array", "items": {"type": "string"}},
                "tier": {"type": "string", "enum": ALL_TIERS},
                "known_at": {"type": "string"},
                "derivation": {"type": "object"}
            }),
        ),
        s(
            "Artifact",
            &["artifact_id", "kind", "hash"],
            json!({
                "artifact_id": {"type": "string"},
                "kind": {"type": "string", "enum": ["slides", "audio", "mp4", "cover", "qa_report", "other"]},
                "hash": {"type": "string"},
                "path_ref": {"type": "string"},
                "producer": {"type": "string"},
                "known_at": {"type": "string"}
            }),
        ),
    ]
}

pub fn color_schema(color: &str) -> Option<ColorSchema> {
    color_schemas().into_iter().find(|c| c.color == color)
}

fn type_ok(want: &Value, got: &Value) -> bool {
    match want {
        Value::String(t) => match t.as_str() {
            "string" => got.is_string(),
            "number" => got.is_number(),
            "integer" => got.is_i64() || got.is_u64(),
            "boolean" => got.is_boolean(),
            "object" => got.is_object(),
            "array" => got.is_array(),
            "null" => got.is_null(),
            _ => true,
        },
        Value::Array(ts) => ts.iter().any(|t| type_ok(t, got)),
        _ => true,
    }
}

/// Validate a payload against its color schema (JSON-Schema
/// subset: required, property types, enums, array item types).
/// Returns all errors, empty = valid.
pub fn validate_payload(color: &str, payload: &Value) -> Vec<String> {
    let Some(cs) = color_schema(color) else {
        return vec![format!(
            "unknown color {color:?}; known: {}",
            color_schemas()
                .iter()
                .map(|c| c.color.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )];
    };
    let Some(obj) = payload.as_object() else {
        return vec!["payload must be a JSON object".into()];
    };
    let mut errors = Vec::new();
    if let Some(required) = cs.schema["required"].as_array() {
        for field in required.iter().filter_map(|v| v.as_str()) {
            if !obj.contains_key(field) || obj[field].is_null() {
                errors.push(format!("{color}.{field} is required"));
            }
        }
    }
    if let Some(props) = cs.schema["properties"].as_object() {
        for (field, spec) in props {
            let Some(value) = obj.get(field) else {
                continue;
            };
            if value.is_null() {
                continue;
            }
            if let Some(want) = spec.get("type") {
                if !type_ok(want, value) {
                    errors.push(format!("{color}.{field} must be {want}, got {value}"));
                    continue;
                }
            }
            if let Some(allowed) = spec.get("enum").and_then(|v| v.as_array()) {
                if !allowed.contains(value) {
                    errors.push(format!(
                        "{color}.{field} must be one of {}, got {value}",
                        Value::Array(allowed.clone())
                    ));
                }
            }
            if let (Some(items), Some(arr)) = (spec.get("items"), value.as_array()) {
                if let Some(want) = items.get("type") {
                    if arr.iter().any(|v| !type_ok(want, v)) {
                        errors.push(format!("{color}.{field} items must be {want}"));
                    }
                }
            }
        }
    }
    // Point-in-time fields must be RFC3339-ish so lexicographic
    // known_at <= as_of comparison is sound.
    for field in ["known_at", "as_of", "published_at"] {
        if let Some(v) = obj.get(field).and_then(|v| v.as_str()) {
            if !is_rfc3339_like(v) {
                errors.push(format!(
                    "{color}.{field} must be RFC3339 (YYYY-MM-DDTHH:MM:SSZ), got {v:?}"
                ));
            }
        }
    }
    errors
}

pub fn is_rfc3339_like(v: &str) -> bool {
    // Date-only is accepted for as_of (feature frames are daily);
    // comparisons normalise date-only to start-of-day UTC.
    let date_ok = v.len() >= 10
        && v.as_bytes().get(4) == Some(&b'-')
        && v.as_bytes().get(7) == Some(&b'-')
        && v[..4].chars().all(|c| c.is_ascii_digit());
    date_ok && (v.len() == 10 || v.as_bytes().get(10) == Some(&b'T'))
}

/// Normalise a timestamp/date for lexicographic comparison.
pub fn normalize_ts(v: &str) -> String {
    if v.len() == 10 {
        format!("{v}T00:00:00Z")
    } else {
        v.to_string()
    }
}

pub fn tier_rank(tier: &str) -> Option<usize> {
    ALL_TIERS.iter().position(|t| *t == tier)
}

/// Who is putting a token. Tier may only be raised by a named
/// review transition or a human (RSI-PLAN §5.3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Producer {
    /// "api" | "human" | "workflow_transition" | "review_transition"
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transition: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// Named reviewer for a tier raise (who/what raised it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier_raise_by: Option<String>,
}

impl Producer {
    pub fn can_raise_tier(&self) -> bool {
        self.kind == "human"
            || self.kind == "review_transition"
            || self
                .transition
                .as_deref()
                .is_some_and(|t| t.to_lowercase().contains("review"))
    }
}

/// Tier-guard rules on put (no laundering):
/// - A Claim entering at tier2_llm/human_verified must come from
///   a review transition or human producer.
/// - Superseding a claim with a higher tier likewise, and the
///   raise must name `tier_raise_by` (provenance).
/// - A FeatureRow's tier may not exceed the minimum tier of the
///   claims it links to (derivation inherits, never upgrades).
pub fn tier_guard(
    color: &str,
    payload: &Value,
    producer: &Producer,
    superseded_tier: Option<&str>,
    linked_claim_tiers: &[String],
) -> Vec<String> {
    let mut errors = Vec::new();
    let tier = payload.get("tier").and_then(|v| v.as_str());
    match color {
        "Claim" => {
            let Some(tier) = tier else { return errors };
            let Some(rank) = tier_rank(tier) else {
                return vec![format!("unknown tier {tier:?}")];
            };
            let verified_rank = tier_rank("tier2_llm").unwrap();
            if rank >= verified_rank && !producer.can_raise_tier() {
                errors.push(format!(
                    "claim tier {tier} may only be produced by a named review \
                     transition or human (producer kind {:?}); fast-glance \
                     extraction must not launder tier",
                    producer.kind
                ));
            }
            if let Some(prev) = superseded_tier {
                if let Some(prev_rank) = tier_rank(prev) {
                    if rank > prev_rank {
                        if !producer.can_raise_tier() {
                            errors.push(format!(
                                "tier raise {prev} -> {tier} requires a review \
                                 transition or human producer"
                            ));
                        }
                        if producer
                            .tier_raise_by
                            .as_deref()
                            .is_none_or(|s| s.trim().is_empty())
                        {
                            errors.push(
                                "tier raise must name producer.tier_raise_by \
                                 (who/what verified it)"
                                    .into(),
                            );
                        }
                    }
                }
            }
        }
        "FeatureRow" => {
            let Some(tier) = tier else { return errors };
            let Some(rank) = tier_rank(tier) else {
                return vec![format!("unknown tier {tier:?}")];
            };
            if let Some(min_rank) = linked_claim_tiers.iter().filter_map(|t| tier_rank(t)).min() {
                if rank > min_rank {
                    errors.push(format!(
                        "feature tier {tier} exceeds minimum linked claim tier {}; \
                         derivations inherit tier, never upgrade it",
                        ALL_TIERS[min_rank]
                    ));
                }
            }
        }
        _ => {}
    }
    errors
}

pub fn token_content_hash(color: &str, payload: &Value) -> String {
    sha256_hex(canonical_json(&json!({"color": color, "payload": payload})).as_bytes())
}

/// Strip text fields for export unless explicitly included.
pub fn export_payload(payload: &Value, include_text: bool) -> Value {
    if include_text {
        return payload.clone();
    }
    let mut out = payload.clone();
    if let Some(obj) = out.as_object_mut() {
        for field in TEXT_FIELDS {
            obj.remove(*field);
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExportManifest {
    pub export_id: String,
    pub format: String,
    /// Honest format label: parquet is NOT produced (no dep).
    pub format_label: String,
    pub color: Option<String>,
    pub as_of: Option<String>,
    pub tier_filter: Option<String>,
    pub include_text: bool,
    pub redaction: String,
    pub row_count: usize,
    pub content_hash: String,
    pub workflow_revisions: Vec<String>,
    pub created_at: String,
}

fn csv_escape(v: &str) -> String {
    if v.contains([',', '"', '\n']) {
        format!("\"{}\"", v.replace('"', "\"\""))
    } else {
        v.to_string()
    }
}

fn flat_value(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

/// Render rows (token JSON objects with id/color/payload/…) as
/// JSONL or CSV. CSV columns are the union of payload keys plus
/// id/color/known_at/tier, sorted for diff stability.
pub fn render_export(format: &str, rows: &[Value], include_text: bool) -> Result<String, String> {
    match format {
        "jsonl" => {
            let mut out = String::new();
            for row in rows {
                let mut row = row.clone();
                if let Some(payload) = row.get("payload").cloned() {
                    row["payload"] = export_payload(&payload, include_text);
                }
                out.push_str(&row.to_string());
                out.push('\n');
            }
            Ok(out)
        }
        "csv" => {
            let mut cols: Vec<String> = vec![
                "id".into(),
                "color".into(),
                "known_at".into(),
                "tier".into(),
            ];
            for row in rows {
                if let Some(payload) = row["payload"].as_object() {
                    for k in payload.keys() {
                        if !include_text && TEXT_FIELDS.contains(&k.as_str()) {
                            continue;
                        }
                        if !cols.contains(k) {
                            cols.push(k.clone());
                        }
                    }
                }
            }
            cols[4..].sort();
            let mut out = cols.join(",");
            out.push('\n');
            for row in rows {
                let cells: Vec<String> = cols
                    .iter()
                    .map(|c| {
                        let v = match c.as_str() {
                            "id" | "color" | "known_at" | "tier" => {
                                row.get(c).cloned().unwrap_or(Value::Null)
                            }
                            _ => row["payload"].get(c).cloned().unwrap_or(Value::Null),
                        };
                        csv_escape(&flat_value(&v))
                    })
                    .collect();
                out.push_str(&cells.join(","));
                out.push('\n');
            }
            Ok(out)
        }
        other => Err(format!(
            "unknown export format {other:?}; use jsonl, csv, or qlib \
             (parquet not produced: no parquet dependency, labelled)"
        )),
    }
}

/// Qlib `narr` feature frame: CSV with `datetime,instrument,
/// $narr_<feature>…` columns (fina-builder ablation layout).
/// Rows are FeatureRow tokens; instrument = ticker when present
/// else entity_id. Absence is visible: a missing feature value
/// renders empty, and absence_flags are not silently dropped —
/// they are counted in the returned notes.
pub fn render_qlib(rows: &[Value]) -> (String, Vec<String>) {
    let mut features: Vec<String> = Vec::new();
    let mut notes = Vec::new();
    for row in rows {
        let p = &row["payload"];
        if let Some(f) = p["feature"].as_str() {
            if !features.contains(&f.to_string()) {
                features.push(f.to_string());
            }
        }
        if let Some(flags) = p["absence_flags"].as_array() {
            if !flags.is_empty() {
                notes.push(format!(
                    "{} {} {} absence_flags={}",
                    p["as_of"].as_str().unwrap_or(""),
                    p["entity_id"].as_str().unwrap_or(""),
                    p["feature"].as_str().unwrap_or(""),
                    Value::Array(flags.clone())
                ));
            }
        }
    }
    features.sort();
    // Pivot by (as_of date, instrument).
    let mut cells: std::collections::BTreeMap<(String, String), Map<String, Value>> =
        Default::default();
    for row in rows {
        let p = &row["payload"];
        let date = p["as_of"]
            .as_str()
            .unwrap_or("")
            .chars()
            .take(10)
            .collect::<String>();
        let instrument = p["ticker"]
            .as_str()
            .or_else(|| p["entity_id"].as_str())
            .unwrap_or("")
            .to_string();
        if date.is_empty() || instrument.is_empty() {
            continue;
        }
        let entry = cells.entry((date, instrument)).or_default();
        if let Some(f) = p["feature"].as_str() {
            entry.insert(f.to_string(), p["value"].clone());
        }
    }
    let mut out = String::from("datetime,instrument");
    for f in &features {
        out.push_str(&format!(",$narr_{f}"));
    }
    out.push('\n');
    for ((date, instrument), values) in cells {
        let mut line = format!("{},{}", csv_escape(&date), csv_escape(&instrument));
        for f in &features {
            line.push(',');
            line.push_str(&csv_escape(&flat_value(
                values.get(f).unwrap_or(&Value::Null),
            )));
        }
        out.push_str(&line);
        out.push('\n');
    }
    (out, notes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn producer(kind: &str) -> Producer {
        Producer {
            kind: kind.into(),
            transition: None,
            run_id: None,
            tier_raise_by: None,
        }
    }

    #[test]
    fn payload_validation_names_missing_and_bad_enum() {
        let errors = validate_payload("Claim", &json!({"claim_id": "c1", "tier": "tier9"}));
        assert!(errors.iter().any(|e| e.contains("known_at")), "{errors:?}");
        assert!(errors.iter().any(|e| e.contains("tier")), "{errors:?}");
        assert!(validate_payload(
            "Claim",
            &json!({"claim_id": "c1", "tier": "tier1_onnx", "known_at": "2026-12-01T00:00:00Z"})
        )
        .is_empty());
        assert!(!validate_payload("Nope", &json!({})).is_empty());
    }

    #[test]
    fn tier_laundering_blocked_review_raise_allowed() {
        let claim =
            json!({"claim_id": "c1", "tier": "tier2_llm", "known_at": "2026-12-01T00:00:00Z"});
        assert!(!tier_guard("Claim", &claim, &producer("api"), None, &[]).is_empty());
        assert!(tier_guard("Claim", &claim, &producer("review_transition"), None, &[]).is_empty());
        // Raise via supersedes needs named raiser.
        let mut p = producer("human");
        assert!(!tier_guard("Claim", &claim, &p, Some("tier1_onnx"), &[]).is_empty());
        p.tier_raise_by = Some("li".into());
        assert!(tier_guard("Claim", &claim, &p, Some("tier1_onnx"), &[]).is_empty());
        // Feature cannot exceed linked claim tier.
        let feature = json!({"entity_id": "NVDA", "feature": "sent", "as_of": "2026-12-02", "tier": "tier2_llm"});
        assert!(!tier_guard(
            "FeatureRow",
            &feature,
            &producer("api"),
            None,
            &["tier1_onnx".into()]
        )
        .is_empty());
        assert!(tier_guard(
            "FeatureRow",
            &feature,
            &producer("api"),
            None,
            &["tier2_llm".into(), "human_verified".into()]
        )
        .is_empty());
    }

    #[test]
    fn exports_redact_text_and_qlib_pivots() {
        let rows = vec![
            json!({"id": "t1", "color": "FeatureRow", "known_at": "2026-12-02T00:00:00Z", "tier": "tier2_llm",
                   "payload": {"entity_id": "NVDA", "ticker": "NVDA", "feature": "sent", "as_of": "2026-12-02", "value": 0.5, "tier": "tier2_llm", "quote": "secret words"}}),
            json!({"id": "t2", "color": "FeatureRow", "known_at": "2026-12-02T00:00:00Z", "tier": "tier2_llm",
                   "payload": {"entity_id": "NVDA", "ticker": "NVDA", "feature": "novelty", "as_of": "2026-12-02", "value": null, "absence_flags": ["no_claims"], "tier": "tier2_llm"}}),
        ];
        let jsonl = render_export("jsonl", &rows, false).unwrap();
        assert!(!jsonl.contains("secret words"), "{jsonl}");
        let csv = render_export("csv", &rows, false).unwrap();
        assert!(csv.starts_with("id,color,known_at,tier,"), "{csv}");
        assert!(!csv.contains("quote"), "{csv}");
        let (qlib, notes) = render_qlib(&rows);
        assert!(
            qlib.starts_with("datetime,instrument,$narr_novelty,$narr_sent"),
            "{qlib}"
        );
        assert!(qlib.contains("2026-12-02,NVDA,,0.5"), "{qlib}");
        assert_eq!(notes.len(), 1);
        assert!(render_export("parquet", &rows, false).is_err());
    }
}
