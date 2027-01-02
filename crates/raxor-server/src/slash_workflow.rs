//! `/r` slash-workflow invocation (RSI R1, docs/SLASH-WORKFLOWS.md).
//!
//! Pure parser + parameter coercion: no DB, no IO. The AG-UI bridge
//! (`bridge.rs`) owns template resolution and launching; this module
//! owns the syntax so it can be unit-tested exhaustively.
//!
//! Canonical syntax (LI): `/r[workflow name](named=params) free text`
//! Conveniences: `/r name(params) text`, `/r[name] text`,
//! `/r name text` (unbracketed name is a single token; use brackets
//! for names with spaces). `//r...` escapes to the literal `/r...`
//! prompt for the agent. `/r` with no name is a usage error.
//!
//! Parameter values: quoted strings (`'...'` / `"..."` with
//! backslash escapes), numbers, `true`/`false`/`null`, JSON
//! arrays/objects, and bare tokens (strings). Free text after the
//! closing `)` (or after the name when there are no parentheses)
//! binds to a declared string parameter named `prompt` when it was
//! not set explicitly; otherwise the bridge stores it as the run's
//! prompt provenance.

use raxor_workflow::template::{ParamSpec, ParamType};
use serde_json::{json, Map, Value};

pub const USAGE: &str = "Usage: /r[workflow name](param=value, other=123) free text prompt\n\
    The bracketed name is the exact workflow template name (spaces allowed). \
    Parameters are comma-separated name=value pairs; quote values that contain \
    spaces, commas or parentheses. Free text after the parameters binds to a \
    string parameter named `prompt` when the workflow declares one. \
    Type //r... to send a literal /r... message to the agent instead.";

/// How a parameter value was written; coercion rules differ (a
/// `secret_ref` parameter, for example, only accepts the JSON form).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueKind {
    Quoted,
    Bare,
    Json,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SlashParam {
    pub name: String,
    /// Parsed value: quoted/bare strings are `Value::String` (bare
    /// `true`/`false`/`null`/numbers are already typed), JSON
    /// arrays/objects are the parsed JSON value.
    pub value: Value,
    /// The raw source text of the value (for error messages and for
    /// string coercion of bare numbers/booleans).
    pub raw: String,
    pub kind: ValueKind,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SlashInvocation {
    pub name: String,
    pub params: Vec<SlashParam>,
    pub free_text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SlashOutcome {
    /// Not a `/r` invocation: ordinary prompt text.
    NotSlash,
    /// `//r...` escape: send this literal text to the agent.
    Literal(String),
    Invocation(SlashInvocation),
    /// Human-readable error, shown in chat; nothing is launched.
    Error(String),
}

/// Is `rest` (the text after a leading `/r` or `//r`) a slash-form
/// boundary? `/rust` is an agent command, not a workflow.
fn is_boundary(rest: &str) -> bool {
    rest.is_empty() || rest.starts_with('[') || rest.starts_with(|c: char| c.is_whitespace())
}

pub fn parse_slash(text: &str) -> SlashOutcome {
    let trimmed = text.trim_start();
    if let Some(rest) = trimmed.strip_prefix("//r") {
        if is_boundary(rest) {
            // Literal text: exactly one slash removed, leading
            // whitespace of the original preserved is not
            // meaningful, so the literal starts at `/r`.
            return SlashOutcome::Literal(format!("/r{rest}"));
        }
        return SlashOutcome::NotSlash;
    }
    let Some(rest) = trimmed.strip_prefix("/r") else {
        return SlashOutcome::NotSlash;
    };
    if !is_boundary(rest) {
        return SlashOutcome::NotSlash;
    }
    match parse_invocation(rest) {
        Ok(inv) => SlashOutcome::Invocation(inv),
        Err(msg) => SlashOutcome::Error(msg),
    }
}

fn parse_invocation(rest: &str) -> Result<SlashInvocation, String> {
    let mut p = Parser {
        chars: rest.chars().collect(),
        pos: 0,
    };
    p.skip_ws();
    if p.at_end() {
        return Err(format!("No workflow name given.\n{USAGE}"));
    }
    let name = if p.peek() == Some('[') {
        p.bump();
        let mut name = String::new();
        loop {
            match p.bump() {
                None => {
                    return Err("Unterminated workflow name: missing closing `]`.\n\
                         Example: /r[Latest file · first row] show the first row"
                        .to_string())
                }
                Some('\\') => match p.bump() {
                    Some(c) => name.push(c),
                    None => {
                        return Err("Unterminated workflow name: missing closing `]`.".to_string())
                    }
                },
                Some(']') => break,
                Some(c) => name.push(c),
            }
        }
        let name = name.trim().to_string();
        if name.is_empty() {
            return Err(format!("Empty workflow name in `/r[]`.\n{USAGE}"));
        }
        name
    } else {
        // Unbracketed single-token name: up to whitespace or `(`.
        let start = p.pos;
        while let Some(c) = p.peek() {
            if c.is_whitespace() || c == '(' {
                break;
            }
            p.bump();
        }
        let name: String = p.chars[start..p.pos].iter().collect();
        if name.is_empty() {
            return Err(format!("No workflow name given.\n{USAGE}"));
        }
        name
    };

    // Parameters only when `(` immediately follows the name/bracket;
    // a spaced `(` starts the free text.
    let mut params = Vec::new();
    if p.peek() == Some('(') {
        p.bump();
        params = p.parse_params(&name)?;
    }
    let free_text: String = p.chars[p.pos..].iter().collect();
    Ok(SlashInvocation {
        name,
        params,
        free_text: free_text.trim().to_string(),
    })
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
}

impl Parser {
    fn at_end(&self) -> bool {
        self.pos >= self.chars.len()
    }
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }
    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += 1;
        Some(c)
    }
    fn skip_ws(&mut self) {
        while self.peek().map(|c| c.is_whitespace()).unwrap_or(false) {
            self.pos += 1;
        }
    }
    fn slice(&self, start: usize, end: usize) -> String {
        self.chars[start..end].iter().collect()
    }

    fn parse_params(&mut self, workflow: &str) -> Result<Vec<SlashParam>, String> {
        let mut params: Vec<SlashParam> = Vec::new();
        loop {
            self.skip_ws();
            match self.peek() {
                None => {
                    return Err(format!(
                        "Unterminated parameter list for workflow \"{workflow}\": \
                         missing closing `)`."
                    ))
                }
                Some(')') => {
                    self.bump();
                    return Ok(params);
                }
                _ => {}
            }
            // Parameter name.
            let name_start = self.pos;
            match self.peek() {
                Some(c) if c.is_ascii_alphabetic() || c == '_' => {
                    self.bump();
                }
                Some(c) => {
                    return Err(format!(
                        "Expected a parameter name in `/r[{workflow}](...)` \
                         but found `{c}`. Parameters look like name=value."
                    ))
                }
                None => unreachable!(),
            }
            while let Some(c) = self.peek() {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    self.bump();
                } else {
                    break;
                }
            }
            let name = self.slice(name_start, self.pos);
            self.skip_ws();
            if self.bump() != Some('=') {
                return Err(format!(
                    "Parameter `{name}` has no value: write {name}=value \
                     (quote the value if it contains spaces)."
                ));
            }
            self.skip_ws();
            let param = self.parse_value(name)?;
            if params.iter().any(|q: &SlashParam| q.name == param.name) {
                return Err(format!(
                    "Parameter `{}` is given twice; keep one value.",
                    param.name
                ));
            }
            params.push(param);
            self.skip_ws();
            match self.bump() {
                Some(',') => continue,
                Some(')') => return Ok(params),
                Some(c) => {
                    return Err(format!(
                        "Expected `,` or `)` after the value of parameter \
                         `{}` but found `{c}`. Quote values that contain \
                         spaces, commas or parentheses.",
                        params.last().map(|q| q.name.as_str()).unwrap_or("")
                    ))
                }
                None => {
                    return Err(format!(
                        "Unterminated parameter list for workflow \
                         \"{workflow}\": missing closing `)`."
                    ))
                }
            }
        }
    }

    fn parse_value(&mut self, name: String) -> Result<SlashParam, String> {
        let start = self.pos;
        match self.peek() {
            None | Some(',') | Some(')') => Err(format!(
                "Parameter `{name}` has no value: write {name}=value."
            )),
            Some(q @ ('"' | '\'')) => {
                self.bump();
                let mut out = String::new();
                loop {
                    match self.bump() {
                        None => {
                            return Err(format!(
                                "Unterminated quoted value for parameter \
                                 `{name}`: missing closing {q}."
                            ))
                        }
                        Some(c) if c == q => break,
                        Some('\\') => match self.bump() {
                            None => {
                                return Err(format!(
                                    "Unterminated quoted value for parameter \
                                     `{name}`: missing closing {q}."
                                ))
                            }
                            Some('n') => out.push('\n'),
                            Some('t') => out.push('\t'),
                            Some('r') => out.push('\r'),
                            Some('u') if q == '"' => {
                                let hex: String = (0..4).filter_map(|_| self.bump()).collect();
                                let code =
                                    u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32);
                                match code {
                                    Some(c) => out.push(c),
                                    None => {
                                        return Err(format!(
                                            "Invalid \\u escape in the value \
                                             of parameter `{name}`."
                                        ))
                                    }
                                }
                            }
                            // \" \' \\ \/ and any other escaped char
                            // stand for the char itself.
                            Some(c) => out.push(c),
                        },
                        Some(c) => out.push(c),
                    }
                }
                Ok(SlashParam {
                    raw: self.slice(start, self.pos),
                    name,
                    value: Value::String(out),
                    kind: ValueKind::Quoted,
                })
            }
            Some('[' | '{') => {
                // Balanced JSON scan respecting strings.
                let mut depth = 0usize;
                let mut in_string = false;
                let mut escaped = false;
                loop {
                    match self.bump() {
                        None => {
                            return Err(format!(
                                "Unterminated JSON value for parameter \
                                 `{name}`."
                            ))
                        }
                        Some(c) if in_string => {
                            if escaped {
                                escaped = false;
                            } else if c == '\\' {
                                escaped = true;
                            } else if c == '"' {
                                in_string = false;
                            }
                        }
                        Some('"') => in_string = true,
                        Some('[' | '{') => depth += 1,
                        Some(']' | '}') => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        Some(_) => {}
                    }
                }
                let raw = self.slice(start, self.pos);
                let value: Value = serde_json::from_str(&raw)
                    .map_err(|e| format!("Parameter `{name}` is not valid JSON ({e}): {raw}"))?;
                Ok(SlashParam {
                    name,
                    value,
                    raw,
                    kind: ValueKind::Json,
                })
            }
            Some(_) => {
                // Bare token: up to whitespace, `,` or `)`.
                while let Some(c) = self.peek() {
                    if c.is_whitespace() || c == ',' || c == ')' {
                        break;
                    }
                    self.bump();
                }
                let raw = self.slice(start, self.pos);
                let value = match raw.as_str() {
                    "true" => json!(true),
                    "false" => json!(false),
                    "null" => Value::Null,
                    _ => match serde_json::from_str::<Value>(&raw) {
                        Ok(v) if v.is_number() => v,
                        _ => Value::String(raw.clone()),
                    },
                };
                Ok(SlashParam {
                    name,
                    value,
                    raw,
                    kind: ValueKind::Bare,
                })
            }
        }
    }
}

fn type_name(t: ParamType) -> &'static str {
    match t {
        ParamType::String => "string",
        ParamType::Number => "number",
        ParamType::Integer => "integer",
        ParamType::Boolean => "boolean",
        ParamType::Object => "object",
        ParamType::Array => "array",
        ParamType::SecretRef => "secret_ref",
    }
}

fn describe_value(p: &SlashParam) -> String {
    match p.kind {
        ValueKind::Quoted => format!("quoted string {}", p.raw),
        ValueKind::Json => format!("JSON {}", p.raw),
        ValueKind::Bare => format!("`{}`", p.raw),
    }
}

/// Coerce one parsed value to the declared parameter type.
fn coerce_one(spec: &ParamSpec, p: &SlashParam) -> Result<Value, String> {
    let mismatch = |want: &str| {
        format!(
            "Parameter `{}` must be {want} (declared type {}), got {}.",
            spec.name,
            type_name(spec.param_type),
            describe_value(p)
        )
    };
    match spec.param_type {
        ParamType::String => match p.kind {
            ValueKind::Quoted => Ok(p.value.clone()),
            // Bare tokens are strings; bare numbers/booleans keep
            // their written form (version=1.2, flag=true).
            ValueKind::Bare => Ok(Value::String(p.raw.clone())),
            ValueKind::Json => Err(mismatch("a string")),
        },
        ParamType::Number => {
            let n = match &p.value {
                Value::Number(n) => n.as_f64(),
                Value::String(s) => s.trim().parse::<f64>().ok(),
                _ => None,
            };
            match n.filter(|n| n.is_finite()) {
                Some(n) => Ok(json!(n)),
                None => Err(mismatch("a number")),
            }
        }
        ParamType::Integer => {
            let n = match &p.value {
                Value::Number(n) => n.as_i64().or_else(|| {
                    n.as_f64()
                        .filter(|f| f.fract() == 0.0 && f.is_finite())
                        .map(|f| f as i64)
                }),
                Value::String(s) => s.trim().parse::<i64>().ok(),
                _ => None,
            };
            match n {
                Some(n) => Ok(json!(n)),
                None => Err(mismatch("an integer")),
            }
        }
        ParamType::Boolean => match &p.value {
            Value::Bool(b) => Ok(json!(b)),
            Value::String(s) if s == "true" => Ok(json!(true)),
            Value::String(s) if s == "false" => Ok(json!(false)),
            _ => Err(mismatch("true or false")),
        },
        ParamType::Object => {
            if p.value.is_object() {
                Ok(p.value.clone())
            } else {
                Err(mismatch("a JSON object like {\"key\": 1}"))
            }
        }
        ParamType::Array => {
            if p.value.is_array() {
                Ok(p.value.clone())
            } else {
                Err(mismatch("a JSON array like [1, 2]"))
            }
        }
        ParamType::SecretRef => {
            // Only the JSON reference form; a bare/quoted value
            // would put a plaintext secret into chat history, the
            // run record and events, so refuse it outright.
            let ok = p.kind == ValueKind::Json
                && p.value
                    .as_object()
                    .map(|m| {
                        m.len() == 1
                            && m.get("secret_ref")
                                .and_then(|r| r.as_str())
                                .map(|s| !s.is_empty() && s.len() <= 256)
                                .unwrap_or(false)
                    })
                    .unwrap_or(false);
            if ok {
                Ok(p.value.clone())
            } else {
                Err(format!(
                    "Parameter `{}` is a secret reference: write \
                     {}={{\"secret_ref\":\"<server-side reference>\"}}. \
                     Plaintext secrets are never accepted in chat.",
                    spec.name, spec.name
                ))
            }
        }
    }
}

/// Validate + coerce an invocation against the template's parameter
/// schema. Returns the parameter object to launch with (defaults
/// are applied later by `validate_params` in the shared launch
/// path), or every human-readable problem found. Free text binds
/// to a declared string `prompt` parameter that was not set
/// explicitly.
pub fn coerce_params(
    specs: &[ParamSpec],
    inv: &SlashInvocation,
) -> Result<Map<String, Value>, Vec<String>> {
    let mut errors = Vec::new();
    let mut out = Map::new();
    for p in &inv.params {
        match specs.iter().find(|s| s.name == p.name) {
            None => {
                let declared: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
                errors.push(if declared.is_empty() {
                    format!(
                        "Unknown parameter `{}`: workflow \"{}\" declares \
                         no parameters.",
                        p.name, inv.name
                    )
                } else {
                    format!(
                        "Unknown parameter `{}` for workflow \"{}\". \
                         Declared parameters: {}.",
                        p.name,
                        inv.name,
                        declared.join(", ")
                    )
                });
            }
            Some(spec) => match coerce_one(spec, p) {
                Ok(v) => {
                    out.insert(spec.name.clone(), v);
                }
                Err(e) => errors.push(e),
            },
        }
    }
    // Free-text prompt binding.
    if !inv.free_text.is_empty() && !out.contains_key("prompt") {
        if let Some(spec) = specs
            .iter()
            .find(|s| s.name == "prompt" && s.param_type == ParamType::String)
        {
            let _ = spec;
            out.insert("prompt".into(), Value::String(inv.free_text.clone()));
        }
    }
    for spec in specs {
        if spec.required
            && spec.default.is_none()
            && !out.contains_key(&spec.name)
            && !inv.params.iter().any(|p| p.name == spec.name)
        {
            errors.push(format!(
                "Missing required parameter `{}` ({}). Add {}=<value>{}.",
                spec.name,
                type_name(spec.param_type),
                spec.name,
                if spec.name == "prompt" {
                    ", or put the prompt as free text after the parameters"
                } else {
                    ""
                }
            ));
        }
    }
    if errors.is_empty() {
        Ok(out)
    } else {
        Err(errors)
    }
}

// ---------------------------------------------------------------------------
// Parameter defaults + natural-language inference.
//
// For workflows that declare the well-known media parameters
// (topics/sectors/period/period_days/source_types/length_*/audience/
// voice/voice_fallback/language/platform/orientation/pace/
// pace_syllables_per_min/pause_seconds/width/height/tone/publish/
// background/background_prompt/pitch_consistency/captions/
// slide_density/topic_filter -- e.g. nip-video-maker), the free-text
// prompt can override the declared defaults:
//
//     explicit (parenthesised params) > inferred (prompt)
//       > language-derived default > declared default
//
// Language coupling: a chosen language (explicit or inferred)
// defaults platform/orientation per field -- zh/Mandarin =>
// wechat + portrait 1080x1920, en => youtube + landscape
// 1280x720 -- labelled `language_default`. An explicit/inferred
// platform or orientation overrides its own field only (e.g.
// Mandarin + landscape => wechat landscape; Mandarin + YouTube
// landscape => youtube landscape); a chosen platform still
// derives an unchosen orientation ahead of the language default.
// The base-default language (en, unmentioned) couples nothing:
// bare invocations keep platform/orientation source `default`.
//
// Inference is deterministic (no LLM in the server path; handlers may
// add a validated LLM fallback downstream -- see
// raxor-nip-handlers resolve_params). It only ever fills parameters
// the template declares, with values validated against the same
// enums/ranges, and every resolved value carries a source label
// (explicit|inferred|default|derived) for the preview shown before
// the run. The TypeScript mirror in slashWorkflow.ts renders the
// same preview in the composer; this module is authoritative.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedParams {
    /// Full parameter object to launch with (defaults applied).
    pub params: Map<String, Value>,
    /// Per-parameter source:
    /// explicit|inferred|language_default|default|derived|prompt.
    pub sources: Map<String, Value>,
    /// Human-readable resolved-params preview line.
    pub preview: String,
    pub inference_method: &'static str,
}

const INFERRED_FIELDS: &[&str] = &[
    "topics",
    "sectors",
    "period",
    "period_days",
    "source_types",
    "length_minutes",
    "length_min_minutes",
    "length_max_minutes",
    "audience",
    "voice",
    "voice_fallback",
    "language",
    "locale",
    "script",
    "style",
    "platform",
    "orientation",
    "pace",
    "pace_syllables_per_min",
    "pause_seconds",
    "width",
    "height",
    "tone",
    "publish",
    "background",
    "background_prompt",
    "pitch_consistency",
    "captions",
    "slide_density",
];

/// Declared default for `background` (bundled nip-video-maker DSL).
pub const DEFAULT_BACKGROUND: &str = "singapore-cbd-watercolor";
/// Declared default for `background_prompt`: light, pale,
/// low-contrast and text-safe so captions stay readable over it.
pub const DEFAULT_BACKGROUND_PROMPT: &str = "Light watercolor Impressionism of \
    Singapore CBD and Marina Bay, pale, low-contrast, text-safe background";
/// Declared default for `pitch_consistency`.
pub const DEFAULT_PITCH_CONSISTENCY: &str = "strict";
/// Declared default for `captions` (on).
pub const DEFAULT_CAPTIONS: bool = true;
/// Declared default for `slide_density`.
pub const DEFAULT_SLIDE_DENSITY: &str = "concise";

fn period_label(days: i64) -> String {
    match days {
        1 => "1 day".into(),
        2 => "2 days".into(),
        7 => "1 week".into(),
        30 => "1 month".into(),
        d if d % 30 == 0 => format!("{} months", d / 30),
        d if d % 7 == 0 => format!("{} weeks", d / 7),
        d => format!("{d} days"),
    }
}

fn parse_period_days(s: &str) -> Option<i64> {
    let s = s.trim().to_lowercase();
    if matches!(
        s.as_str(),
        "today" | "yesterday" | "1 day" | "day" | "daily"
    ) {
        return Some(1);
    }
    let s = s
        .strip_prefix("past ")
        .or_else(|| s.strip_prefix("last "))
        .unwrap_or(&s);
    let mut it = s.split_whitespace();
    let n: i64 = it.next()?.parse().ok()?;
    let mult = match it.next()? {
        "day" | "days" | "d" => 1,
        "week" | "weeks" | "w" => 7,
        "month" | "months" | "mo" => 30,
        _ => return None,
    };
    if n > 0 && it.next().is_none() {
        Some(n * mult)
    } else {
        None
    }
}

/// Whole-phrase (word-boundary) containment on already-lowercased text.
fn contains_phrase(low: &str, phrase: &str) -> Option<usize> {
    let bytes = low.as_bytes();
    let mut start = 0;
    while let Some(pos) = low[start..].find(phrase) {
        let i = start + pos;
        let before_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        let end = i + phrase.len();
        let after_ok = end >= bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return Some(i);
        }
        start = i + 1;
    }
    None
}

/// Earliest-mentioned option wins (deterministic when a prompt
/// names both, e.g. "Ryan ... Eric voice" or portrait + landscape).
fn earliest_phrase<'a>(low: &str, options: &[(&[&str], &'a str)]) -> Option<&'a str> {
    options
        .iter()
        .filter_map(|(phrases, value)| {
            phrases
                .iter()
                .filter_map(|p| contains_phrase(low, p))
                .min()
                .map(|pos| (pos, *value))
        })
        .min_by_key(|(pos, _)| *pos)
        .map(|(_, value)| value)
}

/// Find "<number> <unit>" (unit in `units`) in lowercased text,
/// optionally requiring one of `prefixes` right before the number.
/// Returns (value, byte index of number).
fn find_number_unit(low: &str, units: &[&str], prefixes: &[&str]) -> Option<(f64, usize)> {
    let bytes = low.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric()) {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            if let Ok(n) = low[start..i].parse::<f64>() {
                let rest = low[i..].trim_start_matches([' ', '-']);
                for unit in units {
                    if rest.starts_with(unit) {
                        let end = low.len() - rest.len() + unit.len();
                        let after_ok = end >= bytes.len() || !bytes[end].is_ascii_alphanumeric();
                        if !after_ok {
                            continue;
                        }
                        if prefixes.is_empty() {
                            return Some((n, start));
                        }
                        let before = low[..start].trim_end();
                        if prefixes.iter().any(|p| {
                            before.ends_with(p)
                                && (before.len() == p.len()
                                    || !before.as_bytes()[before.len() - p.len() - 1]
                                        .is_ascii_alphanumeric())
                        }) {
                            return Some((n, start));
                        }
                    }
                }
            }
            continue;
        }
        i += 1;
    }
    None
}

fn num_value(n: f64) -> Value {
    if n == n.trunc() {
        json!(n as i64)
    } else {
        json!(n)
    }
}

/// Strip trailing parameter clauses from a captured custom
/// background description, e.g. "Tokyo skyline watercolor,
/// 7 minutes, Ryan voice, Mandarin, consistent pitch" keeps only
/// the description. Iteratively removes known trailing phrases
/// (length/voice/language/orientation/platform/pace/pitch/publish,
/// English and Chinese) plus the separators/connectors they leave.
fn strip_trailing_background_params(captured: &str) -> String {
    const SUFFIXES: &[&str] = &[
        "concise slides",
        "standard slides",
        "detailed slides",
        "concise slide",
        "standard slide",
        "detailed slide",
        "slides concise",
        "slides standard",
        "slides detailed",
        "no captions",
        "without captions",
        "captions off",
        "captions on",
        "captions",
        "caption",
        "dramatic pitch allowed",
        "consistent pitch",
        "steady pitch",
        "pitch consistency",
        "syllables per minute",
        "syllable per minute",
        "syllables/min",
        "syll/min",
        "faster pace",
        "slower pace",
        "fast pace",
        "slow pace",
        "financial pace",
        "measured pace",
        "ryan voice",
        "eric voice",
        "voice ryan",
        "voice eric",
        "for youtube",
        "on youtube",
        "in mandarin",
        "in chinese",
        "in english",
        "draft only",
        "publish it",
        "mandarin",
        "chinese",
        "english",
        "portrait",
        "landscape",
        "vertical",
        "horizontal",
        "wechat",
        "weixin",
        "youtube",
        "publish",
        "ryan",
        "eric",
        "不要忽高忽低",
        "别忽高忽低",
        "简洁的幻灯片",
        "标准的幻灯片",
        "详细的幻灯片",
        "简洁幻灯片",
        "标准幻灯片",
        "详细幻灯片",
        "不要字幕",
        "不用字幕",
        "关闭字幕",
        "去掉字幕",
        "没有字幕",
        "字幕关闭",
        "无字幕",
        "字幕",
        "音高一致",
        "音高稳定",
        "不要发布",
        "普通话",
        "竖屏",
        "横屏",
        "微信",
        "中文",
        "英文",
        "英语",
        "发布",
        "please",
        "请",
    ];
    let mut s = captured.trim().to_string();
    loop {
        let trimmed = s
            .trim_end_matches([
                ' ', ',', '，', ';', '；', '、', '.', '。', '!', '！', '?', '？', '|',
            ])
            .to_string();
        if trimmed != s {
            s = trimmed;
            continue;
        }
        let low = s.to_lowercase();
        // Numeric length / rate / period: "7 minutes", "5-10 mins",
        // "300 syll/min", "past 2 days", "7分钟", "过去3天".
        let mut stripped = false;
        for unit in [
            "minutes", "minute", "mins", "min", "days", "day", "weeks", "week", "months", "month",
        ] {
            if let Some(head) = low.strip_suffix(unit) {
                let head = head.trim_end();
                let num_start = head
                    .rfind(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'))
                    .map(|i| i + head[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1))
                    .unwrap_or(0);
                let num = &head[num_start..];
                if !num.is_empty()
                    && num
                        .chars()
                        .next()
                        .map(|c| c.is_ascii_digit())
                        .unwrap_or(false)
                {
                    let mut cut = num_start;
                    // Drop a leading "past/last/previous/recent" too.
                    let before = head[..num_start].trim_end();
                    for p in ["past", "last", "previous", "recent"] {
                        if before.to_lowercase().ends_with(p) {
                            cut = before.len() - p.len();
                            break;
                        }
                    }
                    s = s[..cut].to_string();
                    stripped = true;
                    break;
                }
            }
        }
        if stripped {
            continue;
        }
        if let Some(head) = s.strip_suffix("分钟") {
            let head = head.trim_end();
            let num_start = head
                .rfind(|c: char| !c.is_ascii_digit() && c != '.')
                .map(|i| i + head[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1))
                .unwrap_or(0);
            if num_start < head.len() {
                s = head[..num_start].to_string();
                continue;
            }
        }
        let mut matched = false;
        for suffix in SUFFIXES {
            if low.ends_with(suffix) {
                let cut = s.len() - suffix.len();
                // ASCII suffix needs a word boundary before it so a
                // description ending in e.g. "...ryan" as part of a
                // longer word is kept; Chinese suffixes strip
                // directly (no spaces in Chinese clauses).
                let boundary_ok = !suffix.is_ascii()
                    || cut == 0
                    || !s.as_bytes()[cut - 1].is_ascii_alphanumeric();
                if boundary_ok && cut > 0 {
                    s = s[..cut].to_string();
                    matched = true;
                    break;
                }
            }
        }
        if matched {
            continue;
        }
        // Connector left behind by a stripped clause ("... for
        // YouTube" -> "... for"); only after a separator or space.
        let mut connector = false;
        for conn in [" and", " with", " for", " in"] {
            if low.ends_with(conn) && s.len() > conn.len() {
                s = s[..s.len() - conn.len()].to_string();
                connector = true;
                break;
            }
        }
        if !connector {
            break;
        }
    }
    s.trim()
        .trim_end_matches([',', '，', ';', '；', '、', '.', '。'])
        .trim()
        .to_string()
}

/// Background inference: earliest cue wins.
/// `no background`/`不要背景` -> none; `illustrate each page`/
/// `content illustration`/`每页插图` -> content-illustration;
/// `background <description>` / `背景<description>` -> custom with
/// the description captured as background_prompt (original case,
/// trailing parameter clauses stripped). `background music` is not
/// a visual background. Returns (background, prompt, position).
fn infer_background(prompt: &str, low: &str) -> Option<(String, Option<String>)> {
    // (position in padded `low`, tie priority, value, prompt)
    let mut candidates: Vec<(usize, u8, String, Option<String>)> = Vec::new();
    for phrase in [
        "no background",
        "without background",
        "no backdrop",
        "without backdrop",
        "background none",
        "background: none",
        "background off",
        "不要背景",
        "不用背景",
        "没有背景",
        "无背景",
        "背景不要",
        "背景无",
    ] {
        if let Some(pos) = contains_phrase(low, phrase) {
            candidates.push((pos, 0, "none".into(), None));
        }
    }
    for phrase in [
        "illustrate each page",
        "illustrate every page",
        "illustrations for each page",
        "illustration for each page",
        "content illustration",
        "content illustrations",
        "per-page illustration",
        "per page illustration",
        "每页插图",
        "每页配图",
        "每页一张插图",
        "内容插图",
    ] {
        if let Some(pos) = contains_phrase(low, phrase) {
            candidates.push((pos, 0, "content-illustration".into(), None));
        }
    }
    // Custom capture from the whitespace-normalised original so the
    // description keeps its case; positions align with `low`
    // (+1 for its leading space) for ASCII/Chinese prompts.
    let norm = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    let norm_low = norm.to_lowercase();
    let mut search_from = 0;
    while let Some(rel) = norm_low[search_from..].find("background") {
        let at = search_from + rel;
        search_from = at + "background".len();
        let before_ok = at == 0 || !norm_low.as_bytes()[at - 1].is_ascii_alphanumeric();
        let after = at + "background".len();
        let after_ok =
            after >= norm_low.len() || !norm_low.as_bytes()[after].is_ascii_alphanumeric();
        if !before_ok || !after_ok {
            continue;
        }
        let rest = norm[after..].trim_start_matches([' ', ':', '：', '=', '-', '—']);
        let rest = rest
            .strip_prefix("is ")
            .or_else(|| rest.strip_prefix("Is "))
            .unwrap_or(rest);
        let captured = strip_trailing_background_params(rest);
        let cap_low = captured.to_lowercase();
        if captured.is_empty()
            || ["music", "sound", "audio", "noise"]
                .iter()
                .any(|w| cap_low == *w || cap_low.starts_with(&format!("{w} ")))
        {
            continue;
        }
        if matches!(cap_low.as_str(), "none" | "off" | "no") {
            candidates.push((at + 1, 0, "none".into(), None));
        } else if cap_low.starts_with("illustrate each page")
            || cap_low.starts_with("illustrate every page")
            || cap_low.starts_with("content illustration")
        {
            candidates.push((at + 1, 0, "content-illustration".into(), None));
        } else {
            candidates.push((at + 1, 1, "custom".into(), Some(captured)));
        }
        break; // first usable "background ..." clause only
    }
    let mut search_from = 0;
    while let Some(rel) = norm[search_from..].find("背景") {
        let at = search_from + rel;
        search_from = at + "背景".len();
        let rest = norm[search_from..].trim_start_matches([' ', ':', '：', '=', '是', '为']);
        let captured = strip_trailing_background_params(rest);
        if captured.is_empty() {
            continue;
        }
        if captured.starts_with("不要")
            || captured.starts_with("没有")
            || captured.starts_with('无')
        {
            candidates.push((at + 1, 0, "none".into(), None));
        } else if captured.starts_with("每页插图") || captured.starts_with("每页配图") {
            candidates.push((at + 1, 0, "content-illustration".into(), None));
        } else {
            candidates.push((at + 1, 1, "custom".into(), Some(captured)));
        }
        break;
    }
    candidates.sort_by_key(|(pos, prio, _, _)| (*pos, *prio));
    candidates
        .into_iter()
        .next()
        .map(|(_, _, value, prompt)| (value, prompt))
}

/// Deterministic prompt inference: field -> value for fields the
/// prompt actually mentions. Mirrors raxor-nip-handlers
/// resolve_params.infer and slashWorkflow.ts inferPromptParams.
pub fn infer_prompt_params(prompt: &str) -> Map<String, Value> {
    let low = format!(
        " {} ",
        prompt.split_whitespace().collect::<Vec<_>>().join(" ")
    )
    .to_lowercase();
    let mut out = Map::new();
    // Period.
    let period = find_number_unit(
        &low,
        &["days", "day", "weeks", "week", "months", "month"],
        &["past", "last", "previous", "recent"],
    )
    .and_then(|(n, at)| {
        let rest = &low[at..];
        let unit = ["days", "day", "weeks", "week", "months", "month"]
            .iter()
            .find(|u| rest.contains(**u))?;
        parse_period_days(&format!("{} {}", n as i64, unit))
    })
    .or_else(|| {
        if contains_phrase(&low, "today").is_some() || contains_phrase(&low, "yesterday").is_some()
        {
            Some(1)
        } else if contains_phrase(&low, "this week").is_some() {
            Some(7)
        } else if contains_phrase(&low, "this month").is_some() {
            Some(30)
        } else {
            None
        }
    });
    if let Some(days) = period {
        out.insert("period_days".into(), json!(days));
        out.insert("period".into(), json!(period_label(days)));
    }
    // Source types, in mention order. "youtube" also matches the
    // audience use; that is intended (source + audience both read it,
    // audience only when phrased as audience -- see below).
    let mut found: Vec<(usize, &str)> = Vec::new();
    for (phrases, name) in [
        (vec!["youtube", "you tube", "yt"], "youtube"),
        (
            vec!["news", "articles", "article", "headlines", "headline"],
            "news",
        ),
        (vec!["podcasts", "podcast"], "podcast"),
    ] {
        if let Some(pos) = phrases
            .iter()
            .filter_map(|p| contains_phrase(&low, p))
            .min()
        {
            found.push((pos, name));
        }
    }
    if !found.is_empty() {
        found.sort();
        out.insert(
            "source_types".into(),
            Value::Array(found.iter().map(|(_, n)| json!(n)).collect()),
        );
    }
    // Length: range "5-10 minutes" first, then single "7 minutes".
    let mut length_done = false;
    {
        // Range scan: N-M minutes.
        let bytes = low.as_bytes();
        let mut i = 0;
        while i < bytes.len() && !length_done {
            if bytes[i].is_ascii_digit() {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                    i += 1;
                }
                if i < bytes.len() && bytes[i] == b'-' {
                    let hi_start = i + 1;
                    let mut j = hi_start;
                    while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == b'.') {
                        j += 1;
                    }
                    let rest = low[j..].trim_start();
                    if rest.starts_with("minute") || rest.starts_with("min") {
                        if let (Ok(lo), Ok(hi)) = (
                            low[start..i].parse::<f64>(),
                            low[hi_start..j].parse::<f64>(),
                        ) {
                            if lo >= 0.5 && lo < hi && hi <= 120.0 {
                                out.insert("length_min_minutes".into(), num_value(lo));
                                out.insert("length_max_minutes".into(), num_value(hi));
                                out.insert("length_minutes".into(), num_value((lo + hi) / 2.0));
                                length_done = true;
                            }
                        }
                    }
                }
                continue;
            }
            i += 1;
        }
    }
    if !length_done {
        if let Some((n, _)) = find_number_unit(&low, &["minutes", "minute", "mins", "min"], &[]) {
            if (0.5..=120.0).contains(&n) {
                out.insert("length_minutes".into(), num_value(n));
            }
        }
    }
    // Audience.
    let yt =
        contains_phrase(&low, "youtube").is_some() || contains_phrase(&low, "you tube").is_some();
    let wc = contains_phrase(&low, "wechat").is_some()
        || contains_phrase(&low, "weixin").is_some()
        || contains_phrase(&low, "微信").is_some();
    let audience = if yt && wc {
        Some("youtube-wechat")
    } else if contains_phrase(&low, "for beginners").is_some()
        || contains_phrase(&low, "beginner").is_some()
        || contains_phrase(&low, "beginner-friendly").is_some()
    {
        Some("beginners")
    } else if contains_phrase(&low, "for investors").is_some() {
        Some("investors")
    } else if contains_phrase(&low, "general audience").is_some() {
        Some("general")
    } else if wc {
        Some("wechat")
    } else if yt
        && [
            "for youtube",
            "on youtube",
            "youtube only",
            "youtube audience",
            "youtube video",
        ]
        .iter()
        .any(|p| contains_phrase(&low, p).is_some())
    {
        Some("youtube")
    } else {
        None
    };
    if let Some(a) = audience {
        out.insert("audience".into(), json!(a));
    }
    // Tone.
    let cairn = contains_phrase(&low, "cairn").is_some();
    let prof = contains_phrase(&low, "professional").is_some();
    if contains_phrase(&low, "cantonese").is_some() || low.contains("粤语") {
        out.insert("language".into(), json!("zh"));
        out.insert("locale".into(), json!("zh-HK"));
        out.insert("script".into(), json!("traditional"));
    } else if contains_phrase(&low, "taiwan").is_some()
        || low.contains("繁体")
        || low.contains("繁體")
    {
        out.insert("language".into(), json!("zh"));
        out.insert("locale".into(), json!("zh-TW"));
        out.insert("script".into(), json!("traditional"));
    }
    let tone = if cairn && prof {
        Some("cairn/professional")
    } else if cairn {
        Some("cairn")
    } else if prof {
        Some("professional")
    } else {
        ["measured", "columnist", "warm", "casual", "formal"]
            .iter()
            .find(|t| contains_phrase(&low, t).is_some())
            .copied()
    };
    if let Some(t) = tone {
        out.insert("tone".into(), json!(t));
    }
    // Publish: draft/negation beats publish verbs.
    if [
        "do not publish",
        "don't publish",
        "dont publish",
        "do not upload",
        "draft only",
        "no publish",
    ]
    .iter()
    .any(|p| contains_phrase(&low, p).is_some())
    {
        out.insert("publish".into(), json!(false));
    } else if contains_phrase(&low, "publish").is_some()
        || contains_phrase(&low, "upload").is_some()
    {
        out.insert("publish".into(), json!(true));
    }
    // Voice (+ the other as fallback), language, orientation.
    if let Some(voice) = earliest_phrase(&low, &[(&["ryan"], "Ryan"), (&["eric"], "Eric")]) {
        out.insert("voice".into(), json!(voice));
        out.insert(
            "voice_fallback".into(),
            json!(if voice == "Ryan" { "Eric" } else { "Ryan" }),
        );
    }
    if let Some(language) = earliest_phrase(
        &low,
        &[
            (&["mandarin", "chinese", "zh", "中文", "普通话"], "zh"),
            (&["english"], "en"),
        ],
    ) {
        out.insert("language".into(), json!(language));
    }
    if let Some(orientation) = earliest_phrase(
        &low,
        &[
            (&["portrait", "vertical", "竖屏"], "portrait"),
            (&["landscape", "horizontal", "横屏"], "landscape"),
        ],
    ) {
        out.insert("orientation".into(), json!(orientation));
    }
    // Platform: WeChat mention is a platform; YouTube only when
    // phrased as the destination/audience -- a bare "YouTube" is a
    // source (source_types above), not the platform.
    if let Some(platform) = earliest_phrase(
        &low,
        &[
            (&["wechat", "weixin", "微信"], "wechat"),
            (
                &[
                    "for youtube",
                    "on youtube",
                    "youtube only",
                    "youtube audience",
                    "youtube video",
                    "youtube landscape",
                    "youtube portrait",
                    "landscape youtube",
                    "portrait youtube",
                    "youtube platform",
                ],
                "youtube",
            ),
        ],
    ) {
        out.insert("platform".into(), json!(platform));
    }
    // Pace: label + syllables/minute (financial 260, fast 285,
    // slow 230, measured 240); an explicit numeric rate
    // ("260 syllables per minute", "260 syll/min") wins for the
    // rate. Pace is syllables/min, not wpm.
    if let Some(pace) = earliest_phrase(
        &low,
        &[
            (&["faster", "fast pace"], "fast"),
            (&["slower", "slow pace"], "slow"),
            (&["financial pace"], "financial"),
            (&["measured pace"], "measured"),
        ],
    ) {
        let rate = match pace {
            "fast" => 285,
            "slow" => 230,
            "measured" => 240,
            _ => 260,
        };
        out.insert("pace".into(), json!(pace));
        out.insert("pace_syllables_per_min".into(), json!(rate));
    }
    if let Some((n, _)) = find_number_unit(
        &low,
        &[
            "syllables per minute",
            "syllable per minute",
            "syllables/min",
            "syllable/min",
            "syll/min",
        ],
        &[],
    ) {
        if (180.0..=340.0).contains(&n) {
            out.insert("pace_syllables_per_min".into(), num_value(n));
        }
    }
    // Background (+ captured prompt for custom) and pitch
    // consistency. Earliest cue wins for both.
    let background = infer_background(prompt, &low);
    if let Some((value, bg_prompt)) = &background {
        out.insert("background".into(), json!(value));
        if let Some(p) = bg_prompt {
            out.insert("background_prompt".into(), json!(p));
        }
    }
    if let Some(pitch) = earliest_phrase(
        &low,
        &[
            (
                &[
                    "consistent pitch",
                    "steady pitch",
                    "keep pitch consistent",
                    "keep pitch steady",
                    "pitch consistency",
                    "音高一致",
                    "音高稳定",
                    "不要忽高忽低",
                    "别忽高忽低",
                ],
                "strict",
            ),
            (
                &[
                    "dramatic pitch allowed",
                    "dramatic pitch is allowed",
                    "dramatic pitch ok",
                    "dramatic pitch okay",
                    "allow dramatic pitch",
                ],
                "off",
            ),
        ],
    ) {
        out.insert("pitch_consistency".into(), json!(pitch));
    }
    // Captions + slide density; earliest cue wins. Negative
    // phrases start before the "captions"/"字幕" they contain, so
    // "no captions"/"不要字幕" resolve false, not true.
    if let Some(captions) = earliest_phrase(
        &low,
        &[
            (
                &[
                    "no captions",
                    "no caption",
                    "without captions",
                    "without caption",
                    "disable captions",
                    "remove captions",
                    "drop captions",
                    "turn off captions",
                    "captions off",
                    "caption off",
                    "不要字幕",
                    "不用字幕",
                    "关闭字幕",
                    "去掉字幕",
                    "没有字幕",
                    "字幕关闭",
                    "无字幕",
                ],
                "false",
            ),
            (&["captions", "caption", "字幕"], "true"),
        ],
    ) {
        out.insert("captions".into(), json!(captions == "true"));
    }
    if let Some(density) = earliest_phrase(
        &low,
        &[
            (
                &[
                    "concise slides",
                    "concise slide",
                    "concise slide deck",
                    "slides concise",
                    "slide concise",
                    "简洁幻灯片",
                    "简洁的幻灯片",
                ],
                "concise",
            ),
            (
                &[
                    "standard slides",
                    "standard slide",
                    "standard slide deck",
                    "slides standard",
                    "slide standard",
                    "标准幻灯片",
                    "标准的幻灯片",
                ],
                "standard",
            ),
            (
                &[
                    "detailed slides",
                    "detailed slide",
                    "detailed slide deck",
                    "slides detailed",
                    "slide detailed",
                    "详细幻灯片",
                    "详细的幻灯片",
                ],
                "detailed",
            ),
        ],
    ) {
        out.insert("slide_density".into(), json!(density));
    }
    // Topics/sectors from known phrases (ordered, specific first).
    // A captured custom-background description is masked out so its
    // words do not leak into topics/sectors.
    let topic_low = match background.as_ref().and_then(|(_, p)| p.as_ref()) {
        Some(p) => low.replace(&p.to_lowercase(), " "),
        None => low.clone(),
    };
    const TOPICS: &[(&[&str], &str, Option<&str>)] = &[
        (
            &["ai advance", "ai advances", "ai advancement"],
            "AI advance",
            Some("technology"),
        ),
        (
            &["artificial intelligence"],
            "artificial intelligence",
            Some("technology"),
        ),
        (&["equity trading"], "equity trading", Some("equities")),
        (
            &["stock market", "equity market"],
            "equity market",
            Some("equities"),
        ),
        (
            &["semiconductors", "semiconductor", "chips"],
            "semiconductors",
            Some("semiconductors"),
        ),
        (&["cryptocurrency", "crypto", "bitcoin"], "crypto", None),
        (
            &["real estate", "housing"],
            "real estate",
            Some("real estate"),
        ),
        (
            &["biotechnology", "biotech", "healthcare"],
            "healthcare",
            Some("healthcare"),
        ),
        (&["oil and gas", "energy"], "energy", Some("energy")),
        (
            &[
                "macroeconomics",
                "macro",
                "inflation",
                "interest rates",
                "interest rate",
            ],
            "macroeconomics",
            None,
        ),
        (&["investment", "investing"], "investment", None),
        (&["ai"], "AI", Some("technology")),
    ];
    let mut topics: Vec<Value> = Vec::new();
    let mut sectors: Vec<Value> = Vec::new();
    for (phrases, topic, sector) in TOPICS {
        if phrases
            .iter()
            .any(|p| contains_phrase(&topic_low, p).is_some())
            && !topics.iter().any(|t| t == &json!(topic))
        {
            if *topic == "AI"
                && topics.iter().any(|t| {
                    t.as_str()
                        .map(|s| s.starts_with("AI") || s == "artificial intelligence")
                        .unwrap_or(false)
                })
            {
                continue;
            }
            topics.push(json!(topic));
            if let Some(s) = sector {
                if !sectors.iter().any(|x| x == &json!(s)) {
                    sectors.push(json!(s));
                }
            }
        }
    }
    for (phrases, sector) in [
        (vec!["technology sector", "tech sector"], "technology"),
        (vec!["financials", "banking sector"], "financials"),
        (vec!["consumer sector"], "consumer"),
        (vec!["industrials", "industrial"], "industrials"),
        (vec!["healthcare sector"], "healthcare"),
        (vec!["energy sector"], "energy"),
    ] {
        if phrases
            .iter()
            .any(|p| contains_phrase(&topic_low, p).is_some())
            && !sectors.iter().any(|x| x == &json!(sector))
        {
            sectors.push(json!(sector));
        }
    }
    if topics.is_empty() {
        // Residual phrase: strip clauses other fields consumed; a
        // short remainder is the topic ("Nvidia earnings ...").
        const STRIP: &[&str] = &[
            "youtube",
            "you",
            "tube",
            "wechat",
            "weixin",
            "news",
            "articles",
            "article",
            "headlines",
            "headline",
            "podcasts",
            "podcast",
            "publish",
            "upload",
            "cairn",
            "professional",
            "measured",
            "columnist",
            "warm",
            "casual",
            "formal",
            "tone",
            "audience",
            "for",
            "on",
            "and",
            "the",
            "a",
            "an",
            "video",
            "commentary",
            "make",
            "create",
            "about",
            "please",
            "past",
            "last",
            "previous",
            "recent",
            "today",
            "yesterday",
            "this",
            "draft",
            "only",
            "minutes",
            "minute",
            "mins",
            "min",
            "days",
            "day",
            "weeks",
            "week",
            "months",
            "month",
            "ryan",
            "eric",
            "voice",
            "voices",
            "mandarin",
            "chinese",
            "zh",
            "english",
            "portrait",
            "vertical",
            "landscape",
            "horizontal",
            "platform",
            "pace",
            "faster",
            "slower",
            "syllables",
            "syllable",
            "syll",
            "per",
        ];
        // Pace adjectives only strip when a pace was actually
        // inferred ("fast pace" yes, "fast food" no).
        let pace_strip: &[&str] = if out.contains_key("pace") {
            &["fast", "slow", "financial"]
        } else {
            &[]
        };
        // Background/pitch cue words only strip when those fields
        // were actually inferred.
        let mut cue_strip: Vec<&str> = Vec::new();
        if out.contains_key("background") {
            cue_strip.extend([
                "background",
                "backdrop",
                "illustrate",
                "illustration",
                "illustrations",
                "each",
                "every",
                "page",
                "content",
                "without",
                "no",
                "none",
            ]);
        }
        if out.contains_key("pitch_consistency") {
            cue_strip.extend([
                "pitch",
                "consistent",
                "steady",
                "dramatic",
                "allowed",
                "keep",
            ]);
        }
        if out.contains_key("captions") {
            cue_strip.extend([
                "captions", "caption", "without", "no", "off", "on", "disable", "remove", "drop",
                "turn",
            ]);
        }
        if out.contains_key("slide_density") {
            cue_strip.extend(["concise", "standard", "detailed", "slides", "slide", "deck"]);
        }
        let words: Vec<&str> = topic_low
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| {
                w.len() > 1
                    && !STRIP.contains(w)
                    && !pace_strip.contains(w)
                    && !cue_strip.contains(w)
                    && w.parse::<f64>().is_err()
            })
            .collect();
        if (1..=5).contains(&words.len()) {
            topics.push(json!(words.join(" ")));
        }
    }
    if !topics.is_empty() {
        out.insert("topics".into(), Value::Array(topics));
    }
    if !sectors.is_empty() {
        out.insert("sectors".into(), Value::Array(sectors));
    }
    out
}

fn validate_inferred(field: &str, v: &Value) -> Result<Value, String> {
    // Inferred values are constructed valid; explicit values for the
    // well-known fields get the same enum/range checks so a typo
    // fails in chat instead of deep in a handler.
    match field {
        "source_types" => {
            let arr = v.as_array().ok_or("source_types must be an array")?;
            let mut out = Vec::new();
            for item in arr {
                let s = item.as_str().unwrap_or("").to_lowercase();
                let s = match s.as_str() {
                    "yt" => "youtube",
                    "article" | "articles" | "headline" | "headlines" => "news",
                    "podcasts" => "podcast",
                    other => other,
                };
                if !matches!(s, "youtube" | "news" | "podcast") {
                    return Err(format!(
                        "Parameter `source_types`: unknown source type \
                         `{s}` (youtube|news|podcast)."
                    ));
                }
                if !out.iter().any(|x: &Value| x == &json!(s)) {
                    out.push(json!(s));
                }
            }
            if out.is_empty() {
                return Err("Parameter `source_types` must not be empty.".into());
            }
            Ok(Value::Array(out))
        }
        "period" => {
            let s = v.as_str().unwrap_or("");
            parse_period_days(s)
                .map(|d| json!(period_label(d)))
                .ok_or_else(|| {
                    format!(
                        "Parameter `period` value `{s}` not understood \
                         (e.g. \"2 days\", \"1 week\", \"1 month\")."
                    )
                })
        }
        "period_days" => {
            let n = v.as_i64().unwrap_or(0);
            if (1..=366).contains(&n) {
                Ok(json!(n))
            } else {
                Err("Parameter `period_days` must be 1..366.".into())
            }
        }
        "length_minutes" | "length_min_minutes" | "length_max_minutes" => {
            let n = v.as_f64().unwrap_or(0.0);
            if (0.5..=120.0).contains(&n) {
                Ok(num_value(n))
            } else {
                Err(format!(
                    "Parameter `{field}` must be between 0.5 and 120 minutes."
                ))
            }
        }
        "audience" => {
            let s = v
                .as_str()
                .unwrap_or("")
                .to_lowercase()
                .replace([' ', '_'], "-");
            let s = match s.as_str() {
                "youtube+wechat" | "wechat-youtube" => "youtube-wechat",
                other => other,
            };
            if matches!(
                s,
                "youtube-wechat" | "youtube" | "wechat" | "general" | "investors" | "beginners"
            ) {
                Ok(json!(s))
            } else {
                Err(format!(
                    "Parameter `audience` value `{s}` unknown \
                     (youtube-wechat|youtube|wechat|general|investors|beginners)."
                ))
            }
        }
        "voice" | "voice_fallback" => {
            let s = v.as_str().unwrap_or("").trim().to_lowercase();
            match s.as_str() {
                "ryan" => Ok(json!("Ryan")),
                "eric" => Ok(json!("Eric")),
                _ => Err(format!(
                    "Parameter `{field}` value `{s}` unknown (Ryan|Eric)."
                )),
            }
        }
        "language" => {
            let s = v
                .as_str()
                .unwrap_or("")
                .trim()
                .to_lowercase()
                .replace('_', "-");
            match s.as_str() {
                "en" | "english" => Ok(json!("en")),
                "zh" | "zh-cn" | "mandarin" | "chinese" | "中文" | "普通话" => Ok(json!("zh")),
                _ => Err(format!("Parameter `language` value `{s}` unknown (en|zh).")),
            }
        }
        "platform" => {
            let s = v.as_str().unwrap_or("").trim().to_lowercase();
            match s.as_str() {
                "youtube" => Ok(json!("youtube")),
                "wechat" | "weixin" | "微信" => Ok(json!("wechat")),
                _ => Err(format!(
                    "Parameter `platform` value `{s}` unknown (youtube|wechat)."
                )),
            }
        }
        "orientation" => {
            let s = v.as_str().unwrap_or("").trim().to_lowercase();
            match s.as_str() {
                "landscape" | "horizontal" | "横屏" => Ok(json!("landscape")),
                "portrait" | "vertical" | "竖屏" => Ok(json!("portrait")),
                _ => Err(format!(
                    "Parameter `orientation` value `{s}` unknown \
                     (landscape|portrait)."
                )),
            }
        }
        "pace" => {
            let s = v.as_str().unwrap_or("").trim().to_lowercase();
            match s.as_str() {
                "financial" => Ok(json!("financial")),
                "fast" | "faster" => Ok(json!("fast")),
                "slow" | "slower" => Ok(json!("slow")),
                "measured" => Ok(json!("measured")),
                _ => Err(format!(
                    "Parameter `pace` value `{s}` unknown \
                     (financial|fast|slow|measured)."
                )),
            }
        }
        "pace_syllables_per_min" => {
            let n = v.as_f64().unwrap_or(0.0);
            if (180.0..=340.0).contains(&n) {
                Ok(num_value(n))
            } else {
                Err("Parameter `pace_syllables_per_min` must be 180..340 \
                     syllables per minute."
                    .into())
            }
        }
        "pause_seconds" => {
            let n = v.as_f64().unwrap_or(-1.0);
            if (0.0..=1.0).contains(&n) {
                Ok(num_value(n))
            } else {
                Err("Parameter `pause_seconds` must be 0..1.".into())
            }
        }
        "width" | "height" => {
            let n = v.as_i64().unwrap_or(0);
            if n > 0 {
                Ok(json!(n))
            } else {
                Err(format!("Parameter `{field}` must be positive."))
            }
        }
        "tone" => {
            let s = v.as_str().unwrap_or("").to_lowercase();
            if matches!(
                s.as_str(),
                "caixin-hu-shuli"
                    | "cairn/professional"
                    | "cairn"
                    | "professional"
                    | "measured"
                    | "columnist"
                    | "warm"
                    | "casual"
                    | "formal"
            ) {
                Ok(json!(s))
            } else {
                Err(format!(
                    "Parameter `tone` value `{s}` unknown \
                     (cairn/professional|cairn|professional|measured|\
                     columnist|warm|casual|formal)."
                ))
            }
        }
        "background" => {
            let s = v
                .as_str()
                .unwrap_or("")
                .trim()
                .to_lowercase()
                .replace(['_', ' '], "-");
            match s.as_str() {
                "singapore-cbd-watercolor" | "singapore-cbd" | "singapore" | "default" => {
                    Ok(json!(DEFAULT_BACKGROUND))
                }
                "none" | "no-background" | "off" => Ok(json!("none")),
                "content-illustration" | "illustration" | "per-page" | "per-page-illustration" => {
                    Ok(json!("content-illustration"))
                }
                "custom" => Ok(json!("custom")),
                _ => Err(format!(
                    "Parameter `background` value `{s}` unknown \
                     (singapore-cbd-watercolor|none|content-illustration|custom)."
                )),
            }
        }
        "background_prompt" => {
            let s = v.as_str().unwrap_or("").trim();
            if s.is_empty() {
                Err("Parameter `background_prompt` must not be empty.".into())
            } else {
                Ok(json!(s))
            }
        }
        "pitch_consistency" => {
            let s = v.as_str().unwrap_or("").trim().to_lowercase();
            match s.as_str() {
                "strict" | "consistent" | "steady" | "on" => Ok(json!("strict")),
                "off" | "dramatic" | "loose" | "none" => Ok(json!("off")),
                _ => Err(format!(
                    "Parameter `pitch_consistency` value `{s}` unknown (strict|off)."
                )),
            }
        }
        "captions" => match v {
            Value::Bool(b) => Ok(json!(b)),
            Value::String(s) => match s.trim().to_lowercase().as_str() {
                "true" | "on" | "yes" => Ok(json!(true)),
                "false" | "off" | "no" => Ok(json!(false)),
                _ => Err(format!(
                    "Parameter `captions` value `{s}` unknown (true|false)."
                )),
            },
            _ => Err("Parameter `captions` must be true or false.".into()),
        },
        "slide_density" => {
            let s = v
                .as_str()
                .unwrap_or("")
                .trim()
                .to_lowercase()
                .replace(['_', ' '], "-");
            match s.as_str() {
                "concise" | "brief" => Ok(json!("concise")),
                "standard" | "normal" => Ok(json!("standard")),
                "detailed" | "dense" | "full" => Ok(json!("detailed")),
                _ => Err(format!(
                    "Parameter `slide_density` value `{s}` unknown \
                     (concise|standard|detailed)."
                )),
            }
        }
        "topics" => {
            let arr = v.as_array().ok_or("topics must be an array")?;
            if arr.is_empty() || arr.iter().any(|t| !t.is_string()) {
                return Err("Parameter `topics` must be a non-empty array of strings.".into());
            }
            Ok(v.clone())
        }
        _ => Ok(v.clone()),
    }
}

/// Resolve explicit > inferred > language_default > default
/// for every declared
/// parameter, with per-parameter provenance and a preview line.
/// Explicit values come from `coerce_params` (free text binds to a
/// declared `prompt`); inference reads the free text and only fills
/// declared well-known fields that were not set explicitly.
pub fn resolve_params(
    specs: &[ParamSpec],
    inv: &SlashInvocation,
) -> Result<ResolvedParams, Vec<String>> {
    let explicit = coerce_params(specs, inv)?;
    let inferred = infer_prompt_params(&inv.free_text);
    let mut params = Map::new();
    let mut sources = Map::new();
    let mut errors = Vec::new();
    for spec in specs {
        let name = spec.name.as_str();
        if name == "resolved_params" || name == "param_sources" {
            continue; // injected below, derived
        }
        let (value, source) = if let Some(v) = explicit.get(name) {
            let src = if name == "prompt" && !inv.params.iter().any(|p| p.name == "prompt") {
                "prompt"
            } else {
                "explicit"
            };
            (Some(v.clone()), src)
        } else if INFERRED_FIELDS.contains(&name) {
            if let Some(v) = inferred.get(name) {
                (Some(v.clone()), "inferred")
            } else {
                (spec.default.clone(), "default")
            }
        } else {
            (spec.default.clone(), "default")
        };
        if let Some(v) = value {
            let v = if INFERRED_FIELDS.contains(&name) && source != "default" {
                match validate_inferred(name, &v) {
                    Ok(v) => v,
                    Err(e) => {
                        errors.push(e);
                        continue;
                    }
                }
            } else {
                v
            };
            params.insert(name.into(), v);
            sources.insert(name.into(), json!(source));
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    // Explicit background wins over an inferred custom prompt:
    // background=none/content-illustration/singapore-cbd-watercolor
    // with a "background <description>" prompt clause reverts
    // background_prompt to its declared default (explicit
    // background_prompt and explicit background=custom keep it).
    if sources.get("background").and_then(|v| v.as_str()) == Some("explicit")
        && params.get("background").and_then(|v| v.as_str()) != Some("custom")
        && sources.get("background_prompt").and_then(|v| v.as_str()) == Some("inferred")
    {
        match specs
            .iter()
            .find(|s| s.name == "background_prompt")
            .and_then(|s| s.default.clone())
        {
            Some(d) => {
                params.insert("background_prompt".into(), d);
                sources.insert("background_prompt".into(), json!("default"));
            }
            None => {
                params.remove("background_prompt");
                sources.remove("background_prompt");
            }
        }
    }
    // Period label/days sync; explicit days beats label.
    let src_of = |m: &Map<String, Value>, k: &str| {
        m.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string()
    };
    if params.contains_key("period") && params.contains_key("period_days") {
        if src_of(&sources, "period_days") == "explicit" {
            let days = params["period_days"].as_i64().unwrap_or(7);
            params.insert("period".into(), json!(period_label(days)));
            sources.insert("period".into(), json!("explicit"));
        } else if src_of(&sources, "period") == "explicit" {
            if let Some(days) = parse_period_days(params["period"].as_str().unwrap_or("")) {
                params.insert("period_days".into(), json!(days));
                sources.insert("period_days".into(), json!("explicit"));
            }
        }
    }
    // Length bounds contain the target.
    if let (Some(tgt), Some(lo), Some(hi)) = (
        params.get("length_minutes").and_then(|v| v.as_f64()),
        params.get("length_min_minutes").and_then(|v| v.as_f64()),
        params.get("length_max_minutes").and_then(|v| v.as_f64()),
    ) {
        if tgt < lo {
            params.insert("length_min_minutes".into(), num_value(tgt));
            sources.insert("length_min_minutes".into(), json!("derived"));
        }
        if tgt > hi {
            params.insert("length_max_minutes".into(), num_value(tgt));
            sources.insert("length_max_minutes".into(), json!("derived"));
        }
    }
    // Voice fallback must differ from voice; explicit values win,
    // the non-explicit side flips to the other voice.
    if let (Some(voice), Some(fallback)) = (
        params
            .get("voice")
            .and_then(|v| v.as_str())
            .map(String::from),
        params
            .get("voice_fallback")
            .and_then(|v| v.as_str())
            .map(String::from),
    ) {
        if voice == fallback {
            let other = if voice == "Ryan" { "Eric" } else { "Ryan" };
            if src_of(&sources, "voice") == "explicit"
                && src_of(&sources, "voice_fallback") == "explicit"
            {
                return Err(vec![format!(
                    "Parameters `voice` and `voice_fallback` must differ \
                     (both are `{voice}`)."
                )]);
            } else if src_of(&sources, "voice_fallback") != "explicit" {
                params.insert("voice_fallback".into(), json!(other));
                sources.insert("voice_fallback".into(), json!("derived"));
            } else {
                params.insert("voice".into(), json!(other));
                sources.insert("voice".into(), json!("derived"));
            }
        }
    }
    // Pace label chosen but rate still default: derive the rate
    // (an explicit numeric rate always wins for the rate).
    if matches!(src_of(&sources, "pace").as_str(), "explicit" | "inferred")
        && src_of(&sources, "pace_syllables_per_min") == "default"
    {
        let rate = match params.get("pace").and_then(|v| v.as_str()) {
            Some("fast") => 285,
            Some("slow") => 230,
            Some("measured") => 240,
            _ => 260,
        };
        params.insert("pace_syllables_per_min".into(), json!(rate));
        sources.insert("pace_syllables_per_min".into(), json!("derived"));
    }
    // Language coupling, per field: a chosen language defaults an
    // unchosen platform (zh => wechat, en => youtube) and an
    // unchosen orientation (zh => portrait, en => landscape),
    // labelled language_default. Explicit/inferred platform or
    // orientation overrides its own field; a chosen platform
    // drives orientation (wechat portrait, youtube landscape)
    // ahead of the language default. Orientation then drives
    // width/height unless explicit. All-default stays default.
    let chosen =
        |m: &Map<String, Value>, k: &str| matches!(src_of(m, k).as_str(), "explicit" | "inferred");
    let language_default = if chosen(&sources, "language") {
        match params.get("language").and_then(|v| v.as_str()) {
            Some("zh") => Some(("wechat", "portrait")),
            Some("en") => Some(("youtube", "landscape")),
            _ => None,
        }
    } else {
        None
    };
    if params.get("language").and_then(|v| v.as_str()) == Some("zh")
        && src_of(&sources, "locale") == "default"
        && params.contains_key("locale")
    {
        params.insert("locale".into(), json!("zh-CN"));
        sources.insert("locale".into(), json!("language_default"));
        params.insert("script".into(), json!("simplified"));
        sources.insert("script".into(), json!("language_default"));
        if src_of(&sources, "style") == "default" {
            params.insert("style".into(), json!("caixin-hu-shuli"));
            sources.insert("style".into(), json!("language_default"));
        }
        if src_of(&sources, "tone") == "default" {
            params.insert("tone".into(), json!("caixin-hu-shuli"));
            sources.insert("tone".into(), json!("language_default"));
        }
    }
    if let Some((platform, _)) = language_default {
        if params.contains_key("platform") && src_of(&sources, "platform") == "default" {
            params.insert("platform".into(), json!(platform));
            sources.insert("platform".into(), json!("language_default"));
        }
    }
    let mut orientation_effective = chosen(&sources, "orientation");
    if chosen(&sources, "platform") && !orientation_effective && params.contains_key("orientation")
    {
        let orientation = if params.get("platform").and_then(|v| v.as_str()) == Some("wechat") {
            "portrait"
        } else {
            "landscape"
        };
        params.insert("orientation".into(), json!(orientation));
        sources.insert("orientation".into(), json!("derived"));
        orientation_effective = true;
    } else if let Some((_, orientation)) = language_default {
        if !orientation_effective
            && params.contains_key("orientation")
            && src_of(&sources, "orientation") == "default"
        {
            params.insert("orientation".into(), json!(orientation));
            sources.insert("orientation".into(), json!("language_default"));
            orientation_effective = true;
        }
    }
    if orientation_effective {
        let (w, h) = if params.get("orientation").and_then(|v| v.as_str()) == Some("portrait") {
            (1080, 1920)
        } else {
            (1280, 720)
        };
        for (field, value) in [("width", w), ("height", h)] {
            if params.contains_key(field) && src_of(&sources, field) != "explicit" {
                params.insert(field.into(), json!(value));
                sources.insert(field.into(), json!("derived"));
            }
        }
    }
    // Audience sync: chosen wechat platform + default audience.
    if chosen(&sources, "platform")
        && params.get("platform").and_then(|v| v.as_str()) == Some("wechat")
        && src_of(&sources, "audience") == "default"
    {
        params.insert("audience".into(), json!("wechat"));
        sources.insert("audience".into(), json!("derived"));
    }
    // Derived: topic_filter on when topics were chosen (not default);
    // legacy singular topic mirrors topics.
    if params.contains_key("topic_filter")
        && src_of(&sources, "topic_filter") == "default"
        && matches!(src_of(&sources, "topics").as_str(), "explicit" | "inferred")
    {
        params.insert("topic_filter".into(), json!(true));
        sources.insert("topic_filter".into(), json!("derived"));
    }
    if params.contains_key("topic")
        && src_of(&sources, "topic") == "default"
        && matches!(src_of(&sources, "topics").as_str(), "explicit" | "inferred")
    {
        if let Some(arr) = params.get("topics").and_then(|v| v.as_array()) {
            let joined = arr
                .iter()
                .filter_map(|t| t.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            params.insert("topic".into(), json!(joined));
            sources.insert("topic".into(), json!("derived"));
        }
    }
    let preview = preview_line(specs, &params, &sources);
    // Hand provenance to downstream handlers when declared.
    if specs.iter().any(|s| s.name == "resolved_params") {
        params.insert("resolved_params".into(), Value::Object(params.clone()));
        sources.insert("resolved_params".into(), json!("derived"));
    }
    if specs.iter().any(|s| s.name == "param_sources") {
        params.insert("param_sources".into(), Value::Object(sources.clone()));
        sources.insert("param_sources".into(), json!("derived"));
    }
    Ok(ResolvedParams {
        params,
        sources,
        preview,
        inference_method: "deterministic_only",
    })
}

fn preview_line(
    specs: &[ParamSpec],
    params: &Map<String, Value>,
    sources: &Map<String, Value>,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    for spec in specs {
        let name = spec.name.as_str();
        if matches!(name, "resolved_params" | "param_sources" | "prompt") {
            continue;
        }
        if let Some(v) = params.get(name) {
            let src = sources
                .get(name)
                .and_then(|s| s.as_str())
                .unwrap_or("default");
            parts.push(format!("{name}={v} ({src})"));
        }
    }
    format!(
        "Resolved params (explicit > inferred > language_default > default): {} · \
         inference: deterministic_only",
        parts.join(", ")
    )
}

/// CLI: `raxor workflow params resolve [--dsl <path>] "/r[name] ..."`
/// Prints JSON {workflow, params, sources, preview,
/// inference_method}. Without --dsl, the bundled nip-video-maker
/// example schema is used for that workflow name; other names need
/// --dsl (the server resolves published templates by name instead).
pub fn run_params_resolve_cli(args: &[String]) -> i32 {
    const HELP: &str = "Usage: raxor workflow params resolve [--dsl <workflow.raxor>] \"/r[workflow] prompt\"\n\
        Example: raxor workflow params resolve \"/r[nip-video-maker] AI advance past 2 days YouTube and news, 7 minutes\"";
    let mut dsl_path: Option<String> = None;
    let mut text: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dsl" => {
                i += 1;
                dsl_path = args.get(i).cloned();
            }
            "--help" | "-h" => {
                println!("{HELP}");
                return 0;
            }
            other => {
                text = Some(match text {
                    Some(t) => format!("{t} {other}"),
                    None => other.to_string(),
                });
            }
        }
        i += 1;
    }
    let Some(text) = text else {
        eprintln!("{HELP}");
        return 2;
    };
    let inv = match parse_slash(&text) {
        SlashOutcome::Invocation(inv) => inv,
        SlashOutcome::Error(e) => {
            eprintln!("{e}");
            return 2;
        }
        _ => {
            eprintln!("Not a /r workflow invocation.\n{HELP}");
            return 2;
        }
    };
    let source = match &dsl_path {
        Some(path) => match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("Cannot read --dsl {path}: {e}");
                return 2;
            }
        },
        None if inv.name == "nip-video-maker" => {
            include_str!("../../../examples/dsl/nip-video-maker.raxor").to_string()
        }
        None => {
            eprintln!(
                "No schema for workflow \"{}\": pass --dsl <workflow.raxor> \
                 (only nip-video-maker has a bundled example schema).",
                inv.name
            );
            return 2;
        }
    };
    let compiled = match raxor_workflow::dsl::compile(&source) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("DSL compile error: {e}");
            return 2;
        }
    };
    match resolve_params(&compiled.definition.params, &inv) {
        Ok(resolved) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "workflow": inv.name,
                    "prompt": inv.free_text,
                    "params": resolved.params,
                    "sources": resolved.sources,
                    "preview": resolved.preview,
                    "inference_method": resolved.inference_method,
                }))
                .unwrap()
            );
            0
        }
        Err(errors) => {
            eprintln!("{}", errors.join("\n"));
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inv(text: &str) -> SlashInvocation {
        match parse_slash(text) {
            SlashOutcome::Invocation(i) => i,
            other => panic!("expected invocation for {text:?}, got {other:?}"),
        }
    }
    fn err(text: &str) -> String {
        match parse_slash(text) {
            SlashOutcome::Error(e) => e,
            other => panic!("expected error for {text:?}, got {other:?}"),
        }
    }
    fn spec(name: &str, t: ParamType, required: bool) -> ParamSpec {
        ParamSpec {
            name: name.into(),
            param_type: t,
            required,
            default: None,
            description: None,
        }
    }

    #[test]
    fn canonical_bracket_form_with_spaces_and_free_text() {
        let i = inv("/r[Latest file · first row](directory=data, recursive=true) show it please");
        assert_eq!(i.name, "Latest file · first row");
        assert_eq!(i.params.len(), 2);
        assert_eq!(i.params[0].value, json!("data"));
        assert_eq!(i.params[1].value, json!(true));
        assert_eq!(i.free_text, "show it please");
    }

    #[test]
    fn unbracketed_and_bracket_without_params() {
        let i = inv("/r greet(name=Ada) hello there");
        assert_eq!(i.name, "greet");
        assert_eq!(i.free_text, "hello there");
        let i = inv("/r[My Workflow] just do it");
        assert_eq!(i.name, "My Workflow");
        assert!(i.params.is_empty());
        assert_eq!(i.free_text, "just do it");
        let i = inv("/r greet hello there");
        assert_eq!(i.name, "greet");
        assert_eq!(i.free_text, "hello there");
        let i = inv("/r[greet]()");
        assert_eq!(i.free_text, "");
        let i = inv("  /r[greet]");
        assert_eq!(i.name, "greet");
    }

    #[test]
    fn quoted_commas_parens_and_escapes() {
        let i = inv(r#"/r[w](a="x, (y)", b='it\'s, ok', c="say \"hi\"\n") tail"#);
        assert_eq!(i.params[0].value, json!("x, (y)"));
        assert_eq!(i.params[1].value, json!("it's, ok"));
        assert_eq!(i.params[2].value, json!("say \"hi\"\n"));
        assert_eq!(i.free_text, "tail");
    }

    #[test]
    fn json_values_and_bare_types() {
        let i = inv(
            r#"/r[w](obj={"a": [1, {"b": "x,y"}]}, arr=[1, "two", null], n=-2.5e3, t=true, f=false, z=null, s=bare-token_1.2)"#,
        );
        assert_eq!(i.params[0].value, json!({"a": [1, {"b": "x,y"}]}));
        assert_eq!(i.params[0].kind, ValueKind::Json);
        assert_eq!(i.params[1].value, json!([1, "two", null]));
        assert_eq!(i.params[2].value, json!(-2500.0));
        assert_eq!(i.params[3].value, json!(true));
        assert_eq!(i.params[4].value, json!(false));
        assert_eq!(i.params[5].value, Value::Null);
        assert_eq!(i.params[6].value, json!("bare-token_1.2"));
    }

    #[test]
    fn escape_and_non_slash() {
        assert_eq!(
            parse_slash("//r[w](a=1) literal"),
            SlashOutcome::Literal("/r[w](a=1) literal".into())
        );
        assert_eq!(parse_slash("/rust is great"), SlashOutcome::NotSlash);
        assert_eq!(parse_slash("hello /r[w]"), SlashOutcome::NotSlash);
        assert_eq!(parse_slash("//rust"), SlashOutcome::NotSlash);
        assert_eq!(parse_slash("/compact focus"), SlashOutcome::NotSlash);
    }

    #[test]
    fn malformed_inputs_give_specific_errors() {
        assert!(err("/r").contains("Usage: /r[workflow name]"));
        assert!(err("/r   ").contains("No workflow name"));
        assert!(err("/r[] x").contains("Empty workflow name"));
        assert!(err("/r[unclosed").contains("missing closing `]`"));
        assert!(err("/r[w](a=1").contains("missing closing `)`"));
        assert!(err("/r[w](a)").contains("has no value"));
        assert!(err("/r[w](a=)").contains("has no value"));
        assert!(err("/r[w](=1)").contains("Expected a parameter name"));
        assert!(err("/r[w](a=\"unterminated)").contains("Unterminated quoted"));
        assert!(err("/r[w](a={bad json})").contains("not valid JSON"));
        assert!(err("/r[w](a={\"x\":1}").contains("missing closing `)`"));
        assert!(err("/r[w](a=1, a=2)").contains("given twice"));
        assert!(err("/r[w](a=two words)").contains("Quote values"));
        // Trailing comma is tolerated.
        assert_eq!(inv("/r[w](a=1,)").params.len(), 1);
    }

    #[test]
    fn coercion_types_and_prompt_binding() {
        let specs = vec![
            spec("prompt", ParamType::String, true),
            spec("count", ParamType::Integer, false),
            spec("ratio", ParamType::Number, false),
            spec("flag", ParamType::Boolean, false),
            spec("opts", ParamType::Object, false),
            spec("tags", ParamType::Array, false),
            spec("version", ParamType::String, false),
        ];
        let i = inv(
            r#"/r[w](count="3", ratio=1.5, flag='true', opts={"a":1}, tags=[1], version=1.2) do the thing"#,
        );
        let out = coerce_params(&specs, &i).unwrap();
        assert_eq!(out["prompt"], json!("do the thing"));
        assert_eq!(out["count"], json!(3));
        assert_eq!(out["ratio"], json!(1.5));
        assert_eq!(out["flag"], json!(true));
        assert_eq!(out["opts"], json!({"a": 1}));
        assert_eq!(out["tags"], json!([1]));
        assert_eq!(out["version"], json!("1.2"));

        // Explicit prompt wins over free text.
        let i = inv("/r[w](prompt=explicit) free");
        let out = coerce_params(&specs, &i).unwrap();
        assert_eq!(out["prompt"], json!("explicit"));
    }

    #[test]
    fn coercion_errors_are_human_and_collected() {
        let specs = vec![
            spec("count", ParamType::Integer, true),
            spec("flag", ParamType::Boolean, false),
            spec("key", ParamType::SecretRef, false),
        ];
        let i = inv("/r[w](count=1.5, flag=maybe, bogus=1, key=hunter2)");
        let errors = coerce_params(&specs, &i).unwrap_err();
        let joined = errors.join("\n");
        assert!(joined.contains("`count` must be an integer"), "{joined}");
        assert!(joined.contains("`flag` must be true or false"), "{joined}");
        assert!(joined.contains("Unknown parameter `bogus`"), "{joined}");
        assert!(joined.contains("Declared parameters: count, flag, key"));
        assert!(joined.contains("secret reference"), "{joined}");
        assert!(joined.contains("Plaintext secrets are never accepted"));

        // Missing required (no default) is reported; with a default
        // it is not (validate_params applies the default at launch).
        let i = inv("/r[w]()");
        let errors = coerce_params(&specs, &i).unwrap_err();
        assert!(errors[0].contains("Missing required parameter `count`"));
        let mut with_default = specs.clone();
        with_default[0].default = Some(json!(1));
        assert!(coerce_params(&with_default, &i).is_ok());

        // The JSON secret_ref form is accepted.
        let i = inv(r#"/r[w](count=1, key={"secret_ref":"vault/api"})"#);
        let out = coerce_params(&specs, &i).unwrap();
        assert_eq!(out["key"], json!({"secret_ref": "vault/api"}));
        // Quoted plaintext is still refused.
        let i = inv(r#"/r[w](count=1, key="hunter2")"#);
        assert!(coerce_params(&specs, &i).is_err());
    }
    fn nip_specs() -> Vec<ParamSpec> {
        let d = |name: &str, t: ParamType, default: Value| ParamSpec {
            name: name.into(),
            param_type: t,
            required: false,
            default: Some(default),
            description: None,
        };
        vec![
            d("prompt", ParamType::String, json!("")),
            d("topics", ParamType::Array, json!(["investment"])),
            d("sectors", ParamType::Array, json!([])),
            d("topic", ParamType::String, json!("investment")),
            d("period", ParamType::String, json!("1 week")),
            d("period_days", ParamType::Integer, json!(7)),
            d("source_types", ParamType::Array, json!(["podcast"])),
            d("length_minutes", ParamType::Number, json!(7)),
            d("length_min_minutes", ParamType::Number, json!(5)),
            d("length_max_minutes", ParamType::Number, json!(10)),
            d("audience", ParamType::String, json!("youtube-wechat")),
            d("voice", ParamType::String, json!("Ryan")),
            d("voice_fallback", ParamType::String, json!("Eric")),
            d("language", ParamType::String, json!("en")),
            d("locale", ParamType::String, json!("en-US")),
            d("script", ParamType::String, json!("latin")),
            d("style", ParamType::String, json!("cairn/professional")),
            d("platform", ParamType::String, json!("youtube")),
            d("orientation", ParamType::String, json!("landscape")),
            d("pace", ParamType::String, json!("financial")),
            d("pace_syllables_per_min", ParamType::Integer, json!(260)),
            d("pause_seconds", ParamType::Number, json!(0.15)),
            d("width", ParamType::Integer, json!(1280)),
            d("height", ParamType::Integer, json!(720)),
            d("tone", ParamType::String, json!("cairn/professional")),
            d("publish", ParamType::Boolean, json!(false)),
            d("background", ParamType::String, json!(DEFAULT_BACKGROUND)),
            d(
                "background_prompt",
                ParamType::String,
                json!(DEFAULT_BACKGROUND_PROMPT),
            ),
            d(
                "pitch_consistency",
                ParamType::String,
                json!(DEFAULT_PITCH_CONSISTENCY),
            ),
            d("captions", ParamType::Boolean, json!(DEFAULT_CAPTIONS)),
            d(
                "slide_density",
                ParamType::String,
                json!(DEFAULT_SLIDE_DENSITY),
            ),
            d("topic_filter", ParamType::Boolean, json!(false)),
            d("resolved_params", ParamType::Object, json!({})),
            d("param_sources", ParamType::Object, json!({})),
        ]
    }

    #[test]
    fn inference_defaults_and_examples() {
        let specs = nip_specs();
        let r = resolve_params(&specs, &inv("/r[nip-video-maker]")).unwrap();
        assert_eq!(r.params["topics"], json!(["investment"]));
        assert_eq!(r.params["period_days"], json!(7));
        assert_eq!(r.params["source_types"], json!(["podcast"]));
        assert_eq!(r.sources["topics"], json!("default"));
        assert!(r
            .preview
            .contains("explicit > inferred > language_default > default"));

        let r = resolve_params(
            &specs,
            &inv("/r[nip-video-maker] AI advance past 2 days YouTube and news, 7 minutes"),
        )
        .unwrap();
        assert_eq!(r.params["topics"], json!(["AI advance"]));
        assert_eq!(r.params["period"], json!("2 days"));
        assert_eq!(r.params["period_days"], json!(2));
        assert_eq!(r.params["source_types"], json!(["youtube", "news"]));
        assert_eq!(r.params["length_minutes"], json!(7));
        assert_eq!(r.sources["topics"], json!("inferred"));
        assert_eq!(r.sources["audience"], json!("default"));
        assert_eq!(r.params["topic_filter"], json!(true));
        assert_eq!(r.params["resolved_params"]["topics"], json!(["AI advance"]));
        assert_eq!(r.params["param_sources"]["source_types"], json!("inferred"));

        let r = resolve_params(
            &specs,
            &inv("/r[nip-video-maker] equity trading past 1 week podcast"),
        )
        .unwrap();
        assert_eq!(r.params["topics"], json!(["equity trading"]));
        assert_eq!(r.params["sectors"], json!(["equities"]));
        assert_eq!(r.params["period_days"], json!(7));
        assert_eq!(r.params["source_types"], json!(["podcast"]));
        assert_eq!(r.sources["source_types"], json!("inferred"));
    }

    #[test]
    fn inference_explicit_wins_and_validation() {
        let specs = nip_specs();
        let r = resolve_params(&specs, &inv(
            "/r[nip-video-maker](period_days=30, source_types=[\"podcast\"])              AI advance past 2 days YouTube, 3 minutes, professional              tone for beginners, publish it"))
            .unwrap();
        assert_eq!(r.params["period"], json!("1 month"));
        assert_eq!(r.sources["period_days"], json!("explicit"));
        assert_eq!(r.params["source_types"], json!(["podcast"]));
        assert_eq!(r.params["length_minutes"], json!(3));
        assert_eq!(r.params["length_min_minutes"], json!(3));
        assert_eq!(r.params["tone"], json!("professional"));
        assert_eq!(r.params["audience"], json!("beginners"));
        assert_eq!(r.params["publish"], json!(true));

        let err = resolve_params(
            &specs,
            &inv("/r[nip-video-maker](source_types=[\"tiktok\"]) hi"),
        )
        .unwrap_err();
        assert!(err[0].contains("unknown source type"), "{err:?}");
        // Period options.
        for (text, days) in [
            ("investment past 1 day", 1),
            ("investment last 2 days", 2),
            ("investment past 1 month", 30),
        ] {
            let r = resolve_params(&specs, &inv(&format!("/r[nip-video-maker] {text}"))).unwrap();
            assert_eq!(r.params["period_days"], json!(days), "{text}");
        }
    }

    #[test]
    fn voice_pace_language_orientation_platform() {
        let specs = nip_specs();
        // Defaults.
        let r = resolve_params(&specs, &inv("/r[nip-video-maker]")).unwrap();
        for (k, v) in [
            ("voice", json!("Ryan")),
            ("voice_fallback", json!("Eric")),
            ("language", json!("en")),
            ("platform", json!("youtube")),
            ("orientation", json!("landscape")),
            ("pace", json!("financial")),
            ("pace_syllables_per_min", json!(260)),
            ("pause_seconds", json!(0.15)),
            ("width", json!(1280)),
            ("height", json!(720)),
        ] {
            assert_eq!(r.params[k], v, "{k}");
            assert_eq!(r.sources[k], json!("default"), "{k} source");
        }

        // Mandarin portrait WeChat Eric voice faster pace.
        let r = resolve_params(
            &specs,
            &inv("/r[nip-video-maker] Mandarin portrait WeChat Eric voice faster pace"),
        )
        .unwrap();
        assert_eq!(r.params["voice"], json!("Eric"));
        assert_eq!(r.params["voice_fallback"], json!("Ryan"));
        assert_eq!(r.params["language"], json!("zh"));
        assert_eq!(r.params["platform"], json!("wechat"));
        assert_eq!(r.params["orientation"], json!("portrait"));
        assert_eq!(r.params["width"], json!(1080));
        assert_eq!(r.params["height"], json!(1920));
        assert_eq!(r.sources["width"], json!("derived"));
        assert_eq!(r.params["pace"], json!("fast"));
        assert_eq!(r.params["pace_syllables_per_min"], json!(285));
        assert_eq!(r.params["audience"], json!("wechat"));
        // Residual topic: every keyword consumed, topic stays default.
        assert_eq!(r.params["topics"], json!(["investment"]));
        assert_eq!(r.sources["topics"], json!("default"));

        // English landscape YouTube Ryan voice: "landscape
        // YouTube" is destination phrasing, so the platform is
        // inferred (a bare YouTube alone stays a source).
        let r = resolve_params(
            &specs,
            &inv("/r[nip-video-maker] English landscape YouTube Ryan voice"),
        )
        .unwrap();
        assert_eq!(r.params["voice"], json!("Ryan"));
        assert_eq!(r.params["voice_fallback"], json!("Eric"));
        assert_eq!(r.params["language"], json!("en"));
        assert_eq!(r.sources["language"], json!("inferred"));
        assert_eq!(r.params["orientation"], json!("landscape"));
        assert_eq!(r.params["source_types"], json!(["youtube"]));
        assert_eq!(r.params["platform"], json!("youtube"));
        assert_eq!(r.sources["platform"], json!("inferred"));
        assert_eq!(r.params["width"], json!(1280));
        assert_eq!(r.sources["width"], json!("derived"));
        assert_eq!(r.sources["topics"], json!("default"));

        // Destination phrasing does infer the YouTube platform;
        // WeChat alone derives portrait + dims + audience.
        let r = resolve_params(&specs, &inv("/r[nip-video-maker] investment for YouTube")).unwrap();
        assert_eq!(r.params["platform"], json!("youtube"));
        assert_eq!(r.sources["platform"], json!("inferred"));
        assert_eq!(r.params["orientation"], json!("landscape"));
        assert_eq!(r.sources["orientation"], json!("derived"));
        let r = resolve_params(
            &specs,
            &inv("/r[nip-video-maker](platform=wechat) investment"),
        )
        .unwrap();
        assert_eq!(r.params["orientation"], json!("portrait"));
        assert_eq!(r.sources["orientation"], json!("derived"));
        assert_eq!(r.params["width"], json!(1080));
        assert_eq!(r.params["height"], json!(1920));
        assert_eq!(r.params["audience"], json!("wechat"));
        assert_eq!(r.sources["audience"], json!("derived"));

        // Pace variants + numeric syllables/min.
        for (text, pace, rate) in [
            ("investment slower pace", "slow", 230),
            ("investment financial pace", "financial", 260),
            ("investment measured pace", "measured", 240),
            ("investment fast pace", "fast", 285),
        ] {
            let r = resolve_params(&specs, &inv(&format!("/r[nip-video-maker] {text}"))).unwrap();
            assert_eq!(r.params["pace"], json!(pace), "{text}");
            assert_eq!(r.params["pace_syllables_per_min"], json!(rate), "{text}");
        }
        for text in [
            "investment 300 syllables per minute",
            "investment 300 syll/min",
        ] {
            let r = resolve_params(&specs, &inv(&format!("/r[nip-video-maker] {text}"))).unwrap();
            assert_eq!(r.params["pace_syllables_per_min"], json!(300), "{text}");
            assert_eq!(r.sources["pace_syllables_per_min"], json!("inferred"));
        }

        // Explicit overrides inference; aliases canonicalise;
        // explicit dims beat derived; explicit pace derives rate.
        let r = resolve_params(
            &specs,
            &inv("/r[nip-video-maker](voice=ryan, language=mandarin, \
                  orientation=vertical, platform=weixin, pace=slower, \
                  width=720, pause_seconds=0.5) Eric voice English landscape"),
        )
        .unwrap();
        assert_eq!(r.params["voice"], json!("Ryan"));
        assert_eq!(r.params["voice_fallback"], json!("Eric"));
        assert_eq!(r.params["language"], json!("zh"));
        assert_eq!(r.params["orientation"], json!("portrait"));
        assert_eq!(r.params["platform"], json!("wechat"));
        assert_eq!(r.params["pace"], json!("slow"));
        assert_eq!(r.params["pace_syllables_per_min"], json!(230));
        assert_eq!(r.sources["pace_syllables_per_min"], json!("derived"));
        assert_eq!(r.params["width"], json!(720));
        assert_eq!(r.sources["width"], json!("explicit"));
        assert_eq!(r.params["height"], json!(1920));
        assert_eq!(r.params["pause_seconds"], json!(0.5));

        // Validation errors.
        for (text, needle) in [
            ("/r[nip-video-maker](voice=Alex) hi", "`voice`"),
            (
                "/r[nip-video-maker](voice=Ryan, voice_fallback=Ryan) hi",
                "must differ",
            ),
            ("/r[nip-video-maker](language=fr) hi", "`language`"),
            ("/r[nip-video-maker](platform=tiktok) hi", "`platform`"),
            (
                "/r[nip-video-maker](orientation=square) hi",
                "`orientation`",
            ),
            ("/r[nip-video-maker](pace=rapid) hi", "`pace`"),
            (
                "/r[nip-video-maker](pace_syllables_per_min=100) hi",
                "180..340",
            ),
            ("/r[nip-video-maker](pause_seconds=2) hi", "`pause_seconds`"),
            (
                "/r[nip-video-maker](width=0) hi",
                "`width` must be positive",
            ),
            (
                "/r[nip-video-maker](height=-1) hi",
                "`height` must be positive",
            ),
        ] {
            let err = resolve_params(&specs, &inv(text)).unwrap_err();
            assert!(err.join("\n").contains(needle), "{text}: {err:?}");
        }
    }

    #[test]
    fn language_default_coupling() {
        let specs = nip_specs();
        // (invocation, language, platform, platform_src,
        //  orientation, orientation_src, width, height)
        for (text, lang, platform, psrc, orient, osrc, w, h) in [
            // Bare: base defaults, no coupling provenance.
            (
                "/r[nip-video-maker]",
                "en",
                "youtube",
                "default",
                "landscape",
                "default",
                1280,
                720,
            ),
            // Mandarin alone couples wechat + portrait.
            (
                "/r[nip-video-maker] AI advance past 3 days podcast \
              Mandarin Ryan 9 minutes",
                "zh",
                "wechat",
                "language_default",
                "portrait",
                "language_default",
                1080,
                1920,
            ),
            // Explicit language couples the same way.
            (
                "/r[nip-video-maker](language=zh) investment",
                "zh",
                "wechat",
                "language_default",
                "portrait",
                "language_default",
                1080,
                1920,
            ),
            // Chosen English couples youtube + landscape.
            (
                "/r[nip-video-maker] investment English",
                "en",
                "youtube",
                "language_default",
                "landscape",
                "language_default",
                1280,
                720,
            ),
            // Inferred platform+orientation override zh coupling.
            (
                "/r[nip-video-maker] Mandarin YouTube landscape",
                "zh",
                "youtube",
                "inferred",
                "landscape",
                "inferred",
                1280,
                720,
            ),
            // Inferred platform+orientation override en coupling.
            (
                "/r[nip-video-maker] English WeChat portrait",
                "en",
                "wechat",
                "inferred",
                "portrait",
                "inferred",
                1080,
                1920,
            ),
            // Per-field: inferred orientation only; platform
            // still language-defaults. 横屏 is inferred landscape.
            (
                "/r[nip-video-maker] Mandarin 横屏",
                "zh",
                "wechat",
                "language_default",
                "landscape",
                "inferred",
                1280,
                720,
            ),
            // Per-field: explicit platform only; orientation
            // derives from the chosen platform, not language.
            (
                "/r[nip-video-maker](platform=youtube) Mandarin",
                "zh",
                "youtube",
                "explicit",
                "landscape",
                "derived",
                1280,
                720,
            ),
            // Explicit orientation only; platform language-defaults.
            (
                "/r[nip-video-maker](orientation=landscape) Mandarin",
                "zh",
                "wechat",
                "language_default",
                "landscape",
                "explicit",
                1280,
                720,
            ),
            // Chinese cues: 普通话 couples; 微信/竖屏 inferred.
            (
                "/r[nip-video-maker] 普通话",
                "zh",
                "wechat",
                "language_default",
                "portrait",
                "language_default",
                1080,
                1920,
            ),
            (
                "/r[nip-video-maker] English 微信竖屏",
                "en",
                "wechat",
                "inferred",
                "portrait",
                "inferred",
                1080,
                1920,
            ),
        ] {
            let r = resolve_params(&specs, &inv(text)).unwrap();
            assert_eq!(r.params["language"], json!(lang), "{text}");
            assert_eq!(r.params["platform"], json!(platform), "{text}");
            assert_eq!(r.sources["platform"], json!(psrc), "{text}");
            assert_eq!(r.params["orientation"], json!(orient), "{text}");
            assert_eq!(r.sources["orientation"], json!(osrc), "{text}");
            assert_eq!(r.params["width"], json!(w), "{text}");
            assert_eq!(r.params["height"], json!(h), "{text}");
            // Provenance handed downstream matches.
            assert_eq!(r.params["param_sources"]["platform"], json!(psrc), "{text}");
        }
        // Headline example keeps voice/pace/length defaults.
        let r = resolve_params(
            &specs,
            &inv("/r[nip-video-maker] AI advance past 3 days podcast \
             Mandarin Ryan 9 minutes"),
        )
        .unwrap();
        assert_eq!(r.params["voice"], json!("Ryan"));
        assert_eq!(r.params["pace_syllables_per_min"], json!(260));
        assert_eq!(r.params["length_minutes"], json!(9));
        assert_eq!(r.params["period_days"], json!(3));
        assert!(
            r.preview.contains("platform=\"wechat\" (language_default)"),
            "{}",
            r.preview
        );
    }

    #[test]
    fn background_and_pitch_consistency() {
        let specs = nip_specs();
        // Defaults + preview labels.
        let r = resolve_params(&specs, &inv("/r[nip-video-maker]")).unwrap();
        assert_eq!(r.params["background"], json!("singapore-cbd-watercolor"));
        assert_eq!(
            r.params["background_prompt"],
            json!(DEFAULT_BACKGROUND_PROMPT)
        );
        for needle in [
            "watercolor",
            "Impressionism",
            "Singapore CBD",
            "Marina Bay",
            "pale",
            "low-contrast",
            "text-safe",
        ] {
            assert!(
                DEFAULT_BACKGROUND_PROMPT.contains(needle),
                "{needle} in default background_prompt"
            );
        }
        assert_eq!(r.params["pitch_consistency"], json!("strict"));
        for k in ["background", "background_prompt", "pitch_consistency"] {
            assert_eq!(r.sources[k], json!("default"), "{k} source");
        }
        assert!(
            r.preview
                .contains("background=\"singapore-cbd-watercolor\" (default)"),
            "{}",
            r.preview
        );
        assert!(
            r.preview.contains("pitch_consistency=\"strict\" (default)"),
            "{}",
            r.preview
        );

        // none / content-illustration, English and Chinese.
        for (text, want) in [
            ("investment no background", "none"),
            ("investment without background", "none"),
            ("投资 不要背景", "none"),
            ("investment illustrate each page", "content-illustration"),
            ("investment content illustration", "content-illustration"),
            ("投资 每页插图", "content-illustration"),
        ] {
            let r = resolve_params(&specs, &inv(&format!("/r[nip-video-maker] {text}"))).unwrap();
            assert_eq!(r.params["background"], json!(want), "{text}");
            assert_eq!(r.sources["background"], json!("inferred"), "{text}");
        }
        // Background music is not a visual background.
        let r = resolve_params(
            &specs,
            &inv("/r[nip-video-maker] investment background music"),
        )
        .unwrap();
        assert_eq!(r.params["background"], json!("singapore-cbd-watercolor"));
        assert_eq!(r.sources["background"], json!("default"));

        // Custom capture, case preserved, trailing params stripped
        // (and still inferred for their own fields); description
        // words do not leak into topics.
        let r = resolve_params(
            &specs,
            &inv("/r[nip-video-maker] background Tokyo skyline watercolor"),
        )
        .unwrap();
        assert_eq!(r.params["background"], json!("custom"));
        assert_eq!(
            r.params["background_prompt"],
            json!("Tokyo skyline watercolor")
        );
        assert_eq!(r.sources["background_prompt"], json!("inferred"));
        assert_eq!(r.sources["topics"], json!("default"));
        let r = resolve_params(
            &specs,
            &inv("/r[nip-video-maker] background Tokyo skyline watercolor, \
                  7 minutes, Ryan voice, Mandarin, consistent pitch"),
        )
        .unwrap();
        assert_eq!(
            r.params["background_prompt"],
            json!("Tokyo skyline watercolor")
        );
        assert_eq!(r.params["length_minutes"], json!(7));
        assert_eq!(r.params["voice"], json!("Ryan"));
        assert_eq!(r.params["language"], json!("zh"));
        assert_eq!(r.params["pitch_consistency"], json!("strict"));
        assert_eq!(r.sources["pitch_consistency"], json!("inferred"));
        // Chinese custom capture + trailing clauses.
        let r = resolve_params(
            &specs,
            &inv("/r[nip-video-maker] 背景东京天际线水彩，普通话，竖屏，不要忽高忽低"),
        )
        .unwrap();
        assert_eq!(r.params["background"], json!("custom"));
        assert_eq!(r.params["background_prompt"], json!("东京天际线水彩"));
        assert_eq!(r.params["language"], json!("zh"));
        assert_eq!(r.params["orientation"], json!("portrait"));
        assert_eq!(r.params["pitch_consistency"], json!("strict"));
        assert_eq!(r.sources["pitch_consistency"], json!("inferred"));

        // Pitch consistency cues.
        for (text, want) in [
            ("investment consistent pitch", "strict"),
            ("investment steady pitch", "strict"),
            ("投资 音高一致", "strict"),
            ("投资 不要忽高忽低", "strict"),
            ("investment dramatic pitch allowed", "off"),
        ] {
            let r = resolve_params(&specs, &inv(&format!("/r[nip-video-maker] {text}"))).unwrap();
            assert_eq!(r.params["pitch_consistency"], json!(want), "{text}");
            assert_eq!(r.sources["pitch_consistency"], json!("inferred"), "{text}");
        }

        // Explicit wins: background/pitch over inference, and an
        // explicit non-custom background suppresses the inferred
        // custom prompt back to the declared default.
        let r = resolve_params(
            &specs,
            &inv(
                "/r[nip-video-maker](background=none, pitch_consistency=off) \
                  background Tokyo skyline watercolor, consistent pitch",
            ),
        )
        .unwrap();
        assert_eq!(r.params["background"], json!("none"));
        assert_eq!(r.sources["background"], json!("explicit"));
        assert_eq!(r.params["pitch_consistency"], json!("off"));
        assert_eq!(r.sources["pitch_consistency"], json!("explicit"));
        assert_eq!(
            r.params["background_prompt"],
            json!(DEFAULT_BACKGROUND_PROMPT)
        );
        assert_eq!(r.sources["background_prompt"], json!("default"));
        // Explicit background_prompt wins over the inferred capture;
        // background still infers custom. Aliases canonicalise.
        let r = resolve_params(
            &specs,
            &inv("/r[nip-video-maker](background_prompt=\"Paris rooftops\") \
                  background Tokyo skyline watercolor"),
        )
        .unwrap();
        assert_eq!(r.params["background"], json!("custom"));
        assert_eq!(r.sources["background"], json!("inferred"));
        assert_eq!(r.params["background_prompt"], json!("Paris rooftops"));
        assert_eq!(r.sources["background_prompt"], json!("explicit"));
        let r = resolve_params(
            &specs,
            &inv("/r[nip-video-maker](background=content_illustration, \
                  pitch_consistency=consistent) investment"),
        )
        .unwrap();
        assert_eq!(r.params["background"], json!("content-illustration"));
        assert_eq!(r.params["pitch_consistency"], json!("strict"));

        // Validation errors.
        for (text, needle) in [
            ("/r[nip-video-maker](background=banana) hi", "`background`"),
            (
                "/r[nip-video-maker](pitch_consistency=wild) hi",
                "`pitch_consistency`",
            ),
            (
                "/r[nip-video-maker](background_prompt=\"  \") hi",
                "`background_prompt`",
            ),
        ] {
            let err = resolve_params(&specs, &inv(text)).unwrap_err();
            assert!(err.join("\n").contains(needle), "{text}: {err:?}");
        }
    }

    #[test]
    fn captions_and_slide_density() {
        let specs = nip_specs();
        // Defaults (captions on, concise slides) + preview labels;
        // context defaults unchanged.
        let r = resolve_params(&specs, &inv("/r[nip-video-maker]")).unwrap();
        assert_eq!(r.params["captions"], json!(true));
        assert_eq!(r.params["slide_density"], json!("concise"));
        assert_eq!(r.params["background"], json!("singapore-cbd-watercolor"));
        assert_eq!(r.params["pitch_consistency"], json!("strict"));
        assert_eq!(r.params["voice"], json!("Ryan"));
        for k in ["captions", "slide_density"] {
            assert_eq!(r.sources[k], json!("default"), "{k} source");
        }
        assert!(
            r.preview.contains("captions=true (default)"),
            "{}",
            r.preview
        );
        assert!(
            r.preview.contains("slide_density=\"concise\" (default)"),
            "{}",
            r.preview
        );
        // Inference, English and Chinese.
        for (text, want) in [
            ("investment no captions", false),
            ("investment without captions", false),
            ("investment captions off", false),
            ("投资 不要字幕", false),
            ("投资 关闭字幕", false),
            ("investment captions", true),
            ("investment with captions", true),
            ("投资 字幕", true),
            ("投资 加字幕", true),
        ] {
            let r = resolve_params(&specs, &inv(&format!("/r[nip-video-maker] {text}"))).unwrap();
            assert_eq!(r.params["captions"], json!(want), "{text}");
            assert_eq!(r.sources["captions"], json!("inferred"), "{text}");
        }
        for (text, want) in [
            ("investment concise slides", "concise"),
            ("投资 简洁幻灯片", "concise"),
            ("investment standard slides", "standard"),
            ("投资 标准幻灯片", "standard"),
            ("investment detailed slides", "detailed"),
            ("投资 详细幻灯片", "detailed"),
        ] {
            let r = resolve_params(&specs, &inv(&format!("/r[nip-video-maker] {text}"))).unwrap();
            assert_eq!(r.params["slide_density"], json!(want), "{text}");
            assert_eq!(r.sources["slide_density"], json!("inferred"), "{text}");
        }
        // zh WeChat portrait context with both cues.
        let r = resolve_params(
            &specs,
            &inv("/r[nip-video-maker] 普通话 微信 竖屏 不要字幕 详细幻灯片"),
        )
        .unwrap();
        assert_eq!(r.params["language"], json!("zh"));
        assert_eq!(r.params["platform"], json!("wechat"));
        assert_eq!(r.params["orientation"], json!("portrait"));
        assert_eq!(r.params["captions"], json!(false));
        assert_eq!(r.params["slide_density"], json!("detailed"));
        // Cue words do not leak into residual topics.
        let r = resolve_params(
            &specs,
            &inv("/r[nip-video-maker] Nvidia earnings no captions detailed slides"),
        )
        .unwrap();
        assert_eq!(r.params["topics"], json!(["nvidia earnings"]));
        // Explicit wins over inference.
        let r = resolve_params(
            &specs,
            &inv(
                "/r[nip-video-maker](captions=true, slide_density=standard) \
                  investment no captions detailed slides",
            ),
        )
        .unwrap();
        assert_eq!(r.params["captions"], json!(true));
        assert_eq!(r.sources["captions"], json!("explicit"));
        assert_eq!(r.params["slide_density"], json!("standard"));
        assert_eq!(r.sources["slide_density"], json!("explicit"));
        // Validation errors.
        for (text, needle) in [
            (
                "/r[nip-video-maker](slide_density=wild) hi",
                "`slide_density`",
            ),
            ("/r[nip-video-maker](captions=maybe) hi", "`captions`"),
        ] {
            let err = resolve_params(&specs, &inv(text)).unwrap_err();
            assert!(err.join("\n").contains(needle), "{text}: {err:?}");
        }
    }
}
