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
}
