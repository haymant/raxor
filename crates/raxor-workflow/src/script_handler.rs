//! Git-registry script handlers (docs/HANDLER-REGISTRY.md): the
//! `handler.toml` spec, a TOML-subset parser (no new crates), path
//! -> handler-key derivation, and the JSON-Schema subset used to
//! validate script input/output. Pure: git, persistence, approval
//! gates, and process execution live in `raxor-server`.
use crate::template::{EffectClass, HandlerSpec};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// Entry source size cap at discovery/draft time.
pub const MAX_SOURCE_BYTES: usize = 512 * 1024;
/// handler.toml size cap.
pub const MAX_HANDLER_TOML_BYTES: usize = 64 * 1024;
/// Default script timeout when neither spec nor transition sets one.
pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;
/// Hard cap on effective script timeout.
pub const MAX_TIMEOUT_MS: u64 = 600_000;
/// Default stdout/stderr cap.
pub const DEFAULT_MAX_OUTPUT_BYTES: u64 = 256 * 1024;
/// Hard cap on declared output cap.
pub const MAX_OUTPUT_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScriptLanguage {
    Python,
    Typescript,
    Bash,
}

impl ScriptLanguage {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Python => "python",
            Self::Typescript => "typescript",
            Self::Bash => "bash",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "python" => Some(Self::Python),
            "typescript" => Some(Self::Typescript),
            "bash" => Some(Self::Bash),
            _ => None,
        }
    }
    /// The only entry filename accepted for the language. TypeScript
    /// runs under Node's native type stripping (erasable syntax
    /// only: no enums/namespaces/parameter properties).
    pub fn entry_file(&self) -> &'static str {
        match self {
            Self::Python => "main.py",
            Self::Typescript => "main.ts",
            Self::Bash => "main.sh",
        }
    }
    pub fn interpreter(&self) -> &'static str {
        match self {
            Self::Python => "python3",
            Self::Typescript => "node",
            Self::Bash => "bash",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WorkspacePermission {
    #[default]
    None,
    Read,
    Write,
}

impl WorkspacePermission {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Read => "read",
            Self::Write => "write",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "none" => Some(Self::None),
            "read" => Some(Self::Read),
            "write" => Some(Self::Write),
            _ => None,
        }
    }
}

/// Declared permissions. Under a sandboxed executor backend
/// (RSI R4, docs/SANDBOX.md) these become the enforced
/// allowlist: `network` is honoured only under
/// `RAXOR_SANDBOX_NETWORK=declared|allow` (deny is the sandboxed
/// default), `workspace` read is read-only and write is
/// read/write. Under the default explicit `none` backend they
/// are recorded/shown for review but not OS-enforced. `workspace`
/// also controls the script cwd: read/write run in the bound
/// workspace root (the binding is the grant), none runs in an
/// isolated temp dir. `env` names are copied from the server
/// environment when present; everything else is cleared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct HandlerPermissions {
    #[serde(default)]
    pub network: bool,
    #[serde(default)]
    pub workspace: WorkspacePermission,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<String>,
    /// Secret env refs: `NAME` (same server var) or
    /// `NAME=env:SERVER_NAME`. Resolved from the server
    /// environment at execution only; values are never stored
    /// in the registry, logged, or returned in handler output
    /// (the executor redacts them). Missing refs fail closed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_env: Vec<String>,
}

/// Parse one `secret_env` entry into (child name, server var).
pub fn parse_secret_env_ref(entry: &str) -> Result<(String, String), String> {
    let valid = |n: &str| {
        !n.is_empty()
            && n.len() <= 64
            && n.chars()
                .next()
                .is_some_and(|c| c.is_ascii_uppercase() || c == '_')
            && n.chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    };
    match entry.split_once('=') {
        None if valid(entry) => Ok((entry.to_string(), entry.to_string())),
        Some((name, rest)) => {
            let server = rest.strip_prefix("env:").unwrap_or("");
            if valid(name) && valid(server) {
                Ok((name.to_string(), server.to_string()))
            } else {
                Err(format!(
                    "secret_env entry {entry:?} must be NAME or NAME=env:SERVER_NAME"
                ))
            }
        }
        _ => Err(format!(
            "secret_env entry {entry:?} must be NAME or NAME=env:SERVER_NAME"
        )),
    }
}

/// One validated `handler.toml` plus its derived identity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScriptHandlerSpec {
    pub handler_key: String,
    pub namespace: String,
    pub name: String,
    /// Handler directory relative to the repo root,
    /// e.g. `handlers/com.example/files/latest-file`.
    pub path: String,
    pub version: String,
    pub schema_version: u32,
    pub language: ScriptLanguage,
    pub entry: String,
    #[serde(default)]
    pub description: String,
    pub effect_class: EffectClass,
    #[serde(default)]
    pub mutating: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_bytes: Option<u64>,
    pub input_schema: Value,
    pub output_schema: Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retryable_error_classes: Vec<String>,
    #[serde(default)]
    pub permissions: HandlerPermissions,
}

impl ScriptHandlerSpec {
    pub fn handler_spec(&self) -> HandlerSpec {
        HandlerSpec {
            handler_key: self.handler_key.clone(),
            schema_version: self.schema_version,
            input_schema: self.input_schema.clone(),
            output_schema: self.output_schema.clone(),
            effect_class: self.effect_class,
            supports_cancel: true,
            retryable_error_classes: self.retryable_error_classes.clone(),
        }
    }

    /// Durable approval gate required before execution.
    pub fn requires_approval(&self) -> bool {
        self.mutating
            || self.permissions.workspace == WorkspacePermission::Write
            || self.effect_class == EffectClass::ExternalNonIdempotent
    }

    /// Effective timeout: min(spec, transition), default 30s,
    /// capped at 10 minutes.
    pub fn effective_timeout_ms(&self, transition_timeout_ms: Option<u64>) -> u64 {
        let spec = self.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
        let t = transition_timeout_ms.map(|t| t.min(spec)).unwrap_or(spec);
        t.clamp(1, MAX_TIMEOUT_MS)
    }

    pub fn effective_max_output_bytes(&self) -> u64 {
        self.max_output_bytes
            .unwrap_or(DEFAULT_MAX_OUTPUT_BYTES)
            .clamp(1, MAX_OUTPUT_BYTES)
    }
}

/// Pin hash over entry source + handler.toml, so a spec-only change
/// (permissions, schemas, timeout) also changes the pin.
pub fn source_hash(source: &str, handler_toml: &str) -> String {
    let mut h = Sha256::new();
    h.update(source.as_bytes());
    h.update([0u8]);
    h.update(handler_toml.as_bytes());
    hex::encode(h.finalize())
}

fn valid_segment(seg: &str) -> bool {
    // A directory segment may itself be dotted (com.example); each
    // dotted part is [a-z0-9] then [a-z0-9_-]*.
    !seg.is_empty()
        && seg.len() <= 64
        && seg.split('.').all(|part| {
            !part.is_empty()
                && part
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
                && part
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
        })
}

/// Derive (handler_key, namespace, name) from a handler directory
/// path relative to the repo root. Layout:
/// `handlers/<namespace...>/<name>/` with at least namespace + name
/// (2 segments under `handlers/`). Key = segments joined with `.`,
/// hyphens converted to underscores:
/// `handlers/com.example/files/latest-file` ->
/// `com.example.files.latest_file`, namespace `com.example.files`,
/// name `latest-file`.
pub fn handler_key_for_path(dir: &str) -> Result<(String, String, String), String> {
    let dir = dir.trim_matches('/');
    let segments: Vec<&str> = dir.split('/').collect();
    if segments.first() != Some(&"handlers") || segments.len() < 3 {
        return Err(format!(
            "handler path {dir:?} must be handlers/<namespace>/<name> \
             (at least namespace + name under handlers/)"
        ));
    }
    let rest = &segments[1..];
    if rest.len() > 8 {
        return Err(format!(
            "handler path {dir:?} is nested too deep (max 8 segments)"
        ));
    }
    for seg in rest {
        if !valid_segment(seg) {
            return Err(format!(
                "handler path segment {seg:?} in {dir:?} must be lowercase \
                 [a-z0-9._-] starting with a letter or digit"
            ));
        }
    }
    let name = rest[rest.len() - 1].to_string();
    let namespace = rest[..rest.len() - 1].join(".");
    let key = rest.join(".").replace('-', "_");
    if key.len() > 200 {
        return Err(format!("handler key {key:?} exceeds 200 chars"));
    }
    Ok((key, namespace, name))
}

/// Validate a namespace + name pair (draft creation) and return the
/// repo-relative handler directory. `namespace` is dotted
/// (`com.example.files` -> `handlers/com/example/files/<name>`? No:
/// namespace dots stay in one directory segment per dotted part is
/// ambiguous with the on-disk `com.example` style. Drafts write one
/// directory per namespace segment as given split on `/`, or a
/// single dotted segment when given dotted. Both derive the same
/// key; the dotted-single-segment form matches the example layout.
pub fn draft_handler_dir(namespace: &str, name: &str) -> Result<String, String> {
    let namespace = namespace.trim().trim_matches('/');
    if namespace.is_empty() || namespace.contains("..") || namespace.contains('\\') {
        return Err("namespace is required and must not contain '..'".into());
    }
    // Accept "com.example.files" (one dotted segment) or
    // "com/example/files" (nested). Reject anything else.
    let segments: Vec<&str> = namespace.split('/').collect();
    if segments.len() > 7 || segments.iter().any(|s| !valid_segment(s)) {
        return Err(format!(
            "namespace {namespace:?} segments must be lowercase [a-z0-9._-]"
        ));
    }
    if !valid_segment(name) || name.contains('.') {
        return Err(format!(
            "handler name {name:?} must be lowercase [a-z0-9_-] (no dots)"
        ));
    }
    let dir = format!("handlers/{namespace}/{name}");
    handler_key_for_path(&dir)?;
    Ok(dir)
}

// ---------- TOML subset parser ----------
//
// Supports exactly what handler.toml / registry.toml need:
// comments, [section] headers, key = value where value is a basic
// string ("..." with escapes), literal string ('...'), multiline
// basic/literal strings ("""...""" / '''...''', used for JSON
// schemas), integer, boolean, and arrays of strings/integers
// (possibly spanning lines). Anything else is a visible error.

#[derive(Debug, Clone, PartialEq)]
pub enum TomlValue {
    Str(String),
    Int(i64),
    Bool(bool),
    Array(Vec<TomlValue>),
}

impl TomlValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_int(&self) -> Option<i64> {
        match self {
            Self::Int(i) => Some(*i),
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }
    pub fn as_str_array(&self) -> Option<Vec<String>> {
        match self {
            Self::Array(items) => items
                .iter()
                .map(|i| i.as_str().map(str::to_string))
                .collect(),
            _ => None,
        }
    }
}

/// Parsed document: section name ("" for top level) -> key -> value.
pub type TomlDoc = BTreeMap<String, BTreeMap<String, TomlValue>>;

pub fn parse_toml_subset(text: &str) -> Result<TomlDoc, Vec<String>> {
    let mut errors = Vec::new();
    let mut doc: TomlDoc = BTreeMap::new();
    let mut section = String::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0usize;
    let mut line = 1usize;
    let err = |errors: &mut Vec<String>, line: usize, msg: String| {
        errors.push(format!("line {line}: {msg}"));
    };
    while i < chars.len() {
        // Skip whitespace, newlines, comments between entries.
        match chars[i] {
            '\n' => {
                line += 1;
                i += 1;
                continue;
            }
            c if c.is_whitespace() => {
                i += 1;
                continue;
            }
            '#' => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                continue;
            }
            _ => {}
        }
        if chars[i] == '[' {
            // Section header [name] (no array-of-tables).
            let start_line = line;
            i += 1;
            let mut name = String::new();
            let mut closed = false;
            while i < chars.len() && chars[i] != '\n' {
                if chars[i] == ']' {
                    closed = true;
                    i += 1;
                    break;
                }
                name.push(chars[i]);
                i += 1;
            }
            let name = name.trim().to_string();
            if !closed || name.is_empty() || name.starts_with('[') {
                err(
                    &mut errors,
                    start_line,
                    format!("malformed section header [{name}]"),
                );
            } else if !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
            {
                err(
                    &mut errors,
                    start_line,
                    format!("invalid section name {name:?}"),
                );
            } else {
                section = name;
                doc.entry(section.clone()).or_default();
            }
            // Trailing comment allowed.
            while i < chars.len() && chars[i] != '\n' {
                if chars[i] == '#' {
                    while i < chars.len() && chars[i] != '\n' {
                        i += 1;
                    }
                    break;
                }
                if !chars[i].is_whitespace() {
                    err(
                        &mut errors,
                        line,
                        "trailing characters after section header".into(),
                    );
                    break;
                }
                i += 1;
            }
            continue;
        }
        // key = value
        let start_line = line;
        let mut key = String::new();
        while i < chars.len()
            && (chars[i].is_ascii_alphanumeric() || chars[i] == '_' || chars[i] == '-')
        {
            key.push(chars[i]);
            i += 1;
        }
        if key.is_empty() {
            err(
                &mut errors,
                start_line,
                format!("expected key, found {:?}", chars[i]),
            );
            // Skip to next line to resynchronize.
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        while i < chars.len() && (chars[i] == ' ' || chars[i] == '\t') {
            i += 1;
        }
        if i >= chars.len() || chars[i] != '=' {
            err(
                &mut errors,
                start_line,
                format!("expected '=' after key {key:?}"),
            );
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        i += 1;
        while i < chars.len() && (chars[i] == ' ' || chars[i] == '\t') {
            i += 1;
        }
        match parse_toml_value(&chars, &mut i, &mut line) {
            Ok(value) => {
                let table = doc.entry(section.clone()).or_default();
                if table.insert(key.clone(), value).is_some() {
                    err(
                        &mut errors,
                        start_line,
                        format!("duplicate key {key:?} in section [{section}]"),
                    );
                }
            }
            Err(msg) => err(&mut errors, start_line, format!("key {key:?}: {msg}")),
        }
        // Trailing comment / whitespace to end of line.
        while i < chars.len() && chars[i] != '\n' {
            if chars[i] == '#' {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                break;
            }
            if !chars[i].is_whitespace() {
                err(&mut errors, line, "trailing characters after value".into());
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                break;
            }
            i += 1;
        }
    }
    if errors.is_empty() {
        Ok(doc)
    } else {
        Err(errors)
    }
}

fn parse_toml_value(chars: &[char], i: &mut usize, line: &mut usize) -> Result<TomlValue, String> {
    if *i >= chars.len() {
        return Err("missing value".into());
    }
    match chars[*i] {
        '"' => {
            if chars.get(*i + 1) == Some(&'"') && chars.get(*i + 2) == Some(&'"') {
                // Multiline basic string.
                *i += 3;
                if chars.get(*i) == Some(&'\n') {
                    *i += 1;
                    *line += 1;
                }
                let mut out = String::new();
                loop {
                    if *i >= chars.len() {
                        return Err("unterminated multiline string".into());
                    }
                    if chars[*i] == '"'
                        && chars.get(*i + 1) == Some(&'"')
                        && chars.get(*i + 2) == Some(&'"')
                    {
                        *i += 3;
                        break;
                    }
                    if chars[*i] == '\\' {
                        *i += 1;
                        out.push(parse_escape(chars, i, line)?);
                    } else {
                        if chars[*i] == '\n' {
                            *line += 1;
                        }
                        out.push(chars[*i]);
                        *i += 1;
                    }
                }
                Ok(TomlValue::Str(out))
            } else {
                *i += 1;
                let mut out = String::new();
                loop {
                    if *i >= chars.len() || chars[*i] == '\n' {
                        return Err("unterminated string".into());
                    }
                    if chars[*i] == '"' {
                        *i += 1;
                        break;
                    }
                    if chars[*i] == '\\' {
                        *i += 1;
                        out.push(parse_escape(chars, i, line)?);
                    } else {
                        out.push(chars[*i]);
                        *i += 1;
                    }
                }
                Ok(TomlValue::Str(out))
            }
        }
        '\'' => {
            if chars.get(*i + 1) == Some(&'\'') && chars.get(*i + 2) == Some(&'\'') {
                *i += 3;
                if chars.get(*i) == Some(&'\n') {
                    *i += 1;
                    *line += 1;
                }
                let mut out = String::new();
                loop {
                    if *i >= chars.len() {
                        return Err("unterminated multiline literal string".into());
                    }
                    if chars[*i] == '\''
                        && chars.get(*i + 1) == Some(&'\'')
                        && chars.get(*i + 2) == Some(&'\'')
                    {
                        *i += 3;
                        break;
                    }
                    if chars[*i] == '\n' {
                        *line += 1;
                    }
                    out.push(chars[*i]);
                    *i += 1;
                }
                Ok(TomlValue::Str(out))
            } else {
                *i += 1;
                let mut out = String::new();
                loop {
                    if *i >= chars.len() || chars[*i] == '\n' {
                        return Err("unterminated literal string".into());
                    }
                    if chars[*i] == '\'' {
                        *i += 1;
                        break;
                    }
                    out.push(chars[*i]);
                    *i += 1;
                }
                Ok(TomlValue::Str(out))
            }
        }
        '[' => {
            *i += 1;
            let mut items = Vec::new();
            loop {
                // Skip whitespace/newlines/comments inside arrays.
                while *i < chars.len() {
                    match chars[*i] {
                        '\n' => {
                            *line += 1;
                            *i += 1;
                        }
                        c if c.is_whitespace() => *i += 1,
                        '#' => {
                            while *i < chars.len() && chars[*i] != '\n' {
                                *i += 1;
                            }
                        }
                        _ => break,
                    }
                }
                if *i >= chars.len() {
                    return Err("unterminated array".into());
                }
                if chars[*i] == ']' {
                    *i += 1;
                    break;
                }
                items.push(parse_toml_value(chars, i, line)?);
                while *i < chars.len() && (chars[*i] == ' ' || chars[*i] == '\t') {
                    *i += 1;
                }
                if *i < chars.len() && chars[*i] == ',' {
                    *i += 1;
                } else if *i < chars.len() && chars[*i] == ']' {
                    // handled at loop top
                } else if *i < chars.len() && chars[*i] == '\n' {
                    // newline then ] or , handled loosely at top;
                    // a missing comma before the next item errors
                    // when that item is parsed as a value start
                    // only if it cannot start one — accept TOML's
                    // required comma by checking here.
                    let mut j = *i;
                    while j < chars.len() && chars[j].is_whitespace() {
                        j += 1;
                    }
                    if j < chars.len() && chars[j] != ']' {
                        return Err("missing ',' in array".into());
                    }
                } else {
                    return Err("expected ',' or ']' in array".into());
                }
            }
            Ok(TomlValue::Array(items))
        }
        _ => {
            // Bare token: boolean or integer (underscores allowed).
            let mut tok = String::new();
            while *i < chars.len()
                && !chars[*i].is_whitespace()
                && chars[*i] != '#'
                && chars[*i] != ','
                && chars[*i] != ']'
            {
                tok.push(chars[*i]);
                *i += 1;
            }
            match tok.as_str() {
                "true" => Ok(TomlValue::Bool(true)),
                "false" => Ok(TomlValue::Bool(false)),
                _ => tok
                    .replace('_', "")
                    .parse::<i64>()
                    .map(TomlValue::Int)
                    .map_err(|_| {
                        format!(
                            "unsupported value {tok:?} (subset: string, integer, boolean, array)"
                        )
                    }),
            }
        }
    }
}

fn parse_escape(chars: &[char], i: &mut usize, line: &mut usize) -> Result<char, String> {
    if *i >= chars.len() {
        return Err("unterminated escape".into());
    }
    let c = chars[*i];
    *i += 1;
    match c {
        'n' => Ok('\n'),
        't' => Ok('\t'),
        'r' => Ok('\r'),
        '"' => Ok('"'),
        '\\' => Ok('\\'),
        'u' => {
            let hex: String = chars.iter().skip(*i).take(4).collect();
            if hex.len() != 4 {
                return Err("bad \\u escape".into());
            }
            *i += 4;
            let n = u32::from_str_radix(&hex, 16).map_err(|_| "bad \\u escape")?;
            char::from_u32(n).ok_or_else(|| "bad \\u escape".to_string())
        }
        '\n' => {
            // Line-ending backslash in multiline strings: skip
            // following whitespace. Represented as empty via \0
            // filtered by caller? Keep simple: reject.
            let _ = line;
            Err("line-ending backslash is not supported in the TOML subset".into())
        }
        other => Err(format!("unsupported escape \\{other}")),
    }
}

// ---------- handler.toml ----------

const TOP_KEYS: &[&str] = &[
    "version",
    "schema_version",
    "language",
    "entry",
    "description",
    "effect_class",
    "mutating",
    "timeout_ms",
    "max_output_bytes",
    "input_schema",
    "output_schema",
    "tags",
    "retryable_error_classes",
];
const PERMISSION_KEYS: &[&str] = &["network", "workspace", "env", "secret_env"];

/// Parse + validate one `handler.toml` at handler directory `dir`
/// (repo-relative). Collects all errors; an invalid spec must fail
/// registry sync visibly with no partial activation.
pub fn parse_handler_toml(text: &str, dir: &str) -> Result<ScriptHandlerSpec, Vec<String>> {
    let mut errors: Vec<String> = Vec::new();
    if text.len() > MAX_HANDLER_TOML_BYTES {
        errors.push(format!(
            "handler.toml exceeds {MAX_HANDLER_TOML_BYTES} bytes"
        ));
    }
    let (handler_key, namespace, name) = match handler_key_for_path(dir) {
        Ok(v) => v,
        Err(e) => {
            errors.push(e);
            (String::new(), String::new(), String::new())
        }
    };
    let doc = match parse_toml_subset(text) {
        Ok(d) => d,
        Err(mut e) => {
            errors.append(&mut e);
            return Err(errors);
        }
    };
    for section in doc.keys() {
        if !section.is_empty() && section != "permissions" {
            errors.push(format!("unknown section [{section}] (only [permissions])"));
        }
    }
    let top = doc.get("").cloned().unwrap_or_default();
    for key in top.keys() {
        if !TOP_KEYS.contains(&key.as_str()) {
            errors.push(format!("unknown field {key:?} in handler.toml"));
        }
    }
    let perms_doc = doc.get("permissions").cloned().unwrap_or_default();
    for key in perms_doc.keys() {
        if !PERMISSION_KEYS.contains(&key.as_str()) {
            errors.push(format!("unknown field {key:?} in [permissions]"));
        }
    }

    let req_str = |errors: &mut Vec<String>, key: &str| -> String {
        match top.get(key).and_then(|v| v.as_str()) {
            Some(s) => s.to_string(),
            None => {
                errors.push(format!("{key} is required and must be a string"));
                String::new()
            }
        }
    };
    let opt_str = |errors: &mut Vec<String>, key: &str| -> Option<String> {
        match top.get(key) {
            None => None,
            Some(v) => match v.as_str() {
                Some(s) => Some(s.to_string()),
                None => {
                    errors.push(format!("{key} must be a string"));
                    None
                }
            },
        }
    };

    let version = req_str(&mut errors, "version");
    if version.is_empty() || version.len() > 64 {
        errors.push("version must be 1..=64 chars".into());
    }
    let schema_version = match top.get("schema_version") {
        None => 1,
        Some(v) => match v.as_int() {
            Some(n) if (1..=1000).contains(&n) => n as u32,
            _ => {
                errors.push("schema_version must be an integer 1..=1000".into());
                1
            }
        },
    };
    let language_raw = req_str(&mut errors, "language");
    let language = ScriptLanguage::parse(&language_raw);
    if language.is_none() {
        errors.push(format!(
            "language {language_raw:?} must be python|typescript|bash"
        ));
    }
    let language = language.unwrap_or(ScriptLanguage::Python);
    let entry = opt_str(&mut errors, "entry").unwrap_or_else(|| language.entry_file().to_string());
    if entry != language.entry_file() {
        errors.push(format!(
            "entry {entry:?} must be {:?} for language {}",
            language.entry_file(),
            language.as_str()
        ));
    }
    let description = opt_str(&mut errors, "description").unwrap_or_default();
    if description.len() > 2000 {
        errors.push("description exceeds 2000 chars".into());
    }
    let effect_raw = opt_str(&mut errors, "effect_class").unwrap_or_else(|| "pure".into());
    let effect_class = match effect_raw.as_str() {
        "pure" => EffectClass::Pure,
        "local_idempotent" => EffectClass::LocalIdempotent,
        "external_non_idempotent" => EffectClass::ExternalNonIdempotent,
        _ => {
            errors.push(format!(
                "effect_class {effect_raw:?} must be pure|local_idempotent|external_non_idempotent"
            ));
            EffectClass::Pure
        }
    };
    let mutating = match top.get("mutating") {
        None => false,
        Some(v) => v.as_bool().unwrap_or_else(|| {
            errors.push("mutating must be a boolean".into());
            false
        }),
    };
    let timeout_ms = match top.get("timeout_ms") {
        None => None,
        Some(v) => match v.as_int() {
            Some(n) if n >= 100 && n <= MAX_TIMEOUT_MS as i64 => Some(n as u64),
            _ => {
                errors.push(format!("timeout_ms must be 100..={MAX_TIMEOUT_MS}"));
                None
            }
        },
    };
    let max_output_bytes = match top.get("max_output_bytes") {
        None => None,
        Some(v) => match v.as_int() {
            Some(n) if n >= 1024 && n <= MAX_OUTPUT_BYTES as i64 => Some(n as u64),
            _ => {
                errors.push(format!(
                    "max_output_bytes must be 1024..={MAX_OUTPUT_BYTES}"
                ));
                None
            }
        },
    };
    let schema = |errors: &mut Vec<String>, key: &str| -> Value {
        let raw = match top.get(key).and_then(|v| v.as_str()) {
            Some(s) => s.to_string(),
            None => {
                if top.contains_key(key) {
                    errors.push(format!("{key} must be a JSON string"));
                }
                return serde_json::json!({"type": "object"});
            }
        };
        if raw.len() > 64 * 1024 {
            errors.push(format!("{key} exceeds 64KiB"));
            return serde_json::json!({"type": "object"});
        }
        match serde_json::from_str::<Value>(&raw) {
            Ok(v) => {
                if !v.is_object() {
                    errors.push(format!("{key} must be a JSON object schema"));
                }
                if let Some(t) = v.get("type").and_then(|t| t.as_str()) {
                    if t != "object" {
                        errors.push(format!(
                            "{key}.type must be \"object\" (script input/output are objects)"
                        ));
                    }
                }
                errors.extend(
                    validate_schema_subset(&v, key)
                        .into_iter()
                        .map(|e| format!("{key}: {e}")),
                );
                v
            }
            Err(e) => {
                errors.push(format!("{key} is not valid JSON: {e}"));
                serde_json::json!({"type": "object"})
            }
        }
    };
    let input_schema = schema(&mut errors, "input_schema");
    let output_schema = schema(&mut errors, "output_schema");

    let str_array = |errors: &mut Vec<String>,
                     table: &BTreeMap<String, TomlValue>,
                     key: &str,
                     max: usize|
     -> Vec<String> {
        match table.get(key) {
            None => Vec::new(),
            Some(v) => match v.as_str_array() {
                Some(items) => {
                    if items.len() > max {
                        errors.push(format!("{key} has more than {max} entries"));
                    }
                    items
                }
                None => {
                    errors.push(format!("{key} must be an array of strings"));
                    Vec::new()
                }
            },
        }
    };
    let tags = str_array(&mut errors, &top, "tags", 32);
    for tag in &tags {
        if tag.is_empty()
            || tag.len() > 64
            || !tag
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        {
            errors.push(format!("tag {tag:?} must be [A-Za-z0-9._-]{{1,64}}"));
        }
    }
    let retryable_error_classes = str_array(&mut errors, &top, "retryable_error_classes", 16);
    for class in &retryable_error_classes {
        if class.is_empty()
            || class.len() > 64
            || !class
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        {
            errors.push(format!(
                "retryable_error_classes entry {class:?} must be [a-z0-9_]{{1,64}}"
            ));
        }
    }

    let network = match perms_doc.get("network") {
        None => false,
        Some(v) => v.as_bool().unwrap_or_else(|| {
            errors.push("permissions.network must be a boolean".into());
            false
        }),
    };
    let workspace_raw = perms_doc
        .get("workspace")
        .and_then(|v| v.as_str())
        .unwrap_or("none")
        .to_string();
    let workspace = WorkspacePermission::parse(&workspace_raw).unwrap_or_else(|| {
        errors.push(format!(
            "permissions.workspace {workspace_raw:?} must be none|read|write"
        ));
        WorkspacePermission::None
    });
    let env = str_array(&mut errors, &perms_doc, "env", 32);
    for name in &env {
        let valid = !name.is_empty()
            && name.len() <= 64
            && name
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_uppercase() || c == '_')
            && name
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
        if !valid {
            errors.push(format!(
                "permissions.env entry {name:?} must be an env var name [A-Z_][A-Z0-9_]*"
            ));
        }
    }

    let secret_env = str_array(&mut errors, &perms_doc, "secret_env", 32);
    for entry in &secret_env {
        if let Err(e) = parse_secret_env_ref(entry) {
            errors.push(format!("permissions.{e}"));
        }
    }

    if !errors.is_empty() {
        return Err(errors);
    }
    Ok(ScriptHandlerSpec {
        handler_key,
        namespace,
        name,
        path: dir.trim_matches('/').to_string(),
        version,
        schema_version,
        language,
        entry,
        description,
        effect_class,
        mutating,
        timeout_ms,
        max_output_bytes,
        input_schema,
        output_schema,
        tags,
        retryable_error_classes,
        permissions: HandlerPermissions {
            network,
            workspace,
            env,
            secret_env,
        },
    })
}

fn toml_basic_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn toml_literal_multiline(s: &str) -> String {
    // JSON schemas: literal multiline unless the text itself
    // contains the terminator, then fall back to escaped basic.
    if s.contains("'''") {
        toml_basic_string(s)
    } else {
        format!("'''\n{s}\n'''")
    }
}

/// Render a handler.toml for draft creation. Round-trips through
/// [`parse_handler_toml`].
#[allow(clippy::too_many_arguments)]
pub fn render_handler_toml(
    version: &str,
    language: ScriptLanguage,
    description: &str,
    effect_class: EffectClass,
    mutating: bool,
    input_schema: &Value,
    output_schema: &Value,
    tags: &[String],
    permissions: &HandlerPermissions,
) -> String {
    let effect = match effect_class {
        EffectClass::Pure => "pure",
        EffectClass::LocalIdempotent => "local_idempotent",
        EffectClass::ExternalNonIdempotent => "external_non_idempotent",
    };
    let array = |items: &[String]| {
        format!(
            "[{}]",
            items
                .iter()
                .map(|i| toml_basic_string(i))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    format!(
        "version = {}\nschema_version = 1\nlanguage = {}\nentry = {}\ndescription = {}\neffect_class = {}\nmutating = {}\ntags = {}\nretryable_error_classes = []\ninput_schema = {}\noutput_schema = {}\n\n[permissions]\nnetwork = {}\nworkspace = {}\nenv = {}\nsecret_env = {}\n",
        toml_basic_string(version),
        toml_basic_string(language.as_str()),
        toml_basic_string(language.entry_file()),
        toml_basic_string(description),
        toml_basic_string(effect),
        mutating,
        array(tags),
        toml_literal_multiline(&serde_json::to_string_pretty(input_schema).unwrap_or_default()),
        toml_literal_multiline(&serde_json::to_string_pretty(output_schema).unwrap_or_default()),
        permissions.network,
        toml_basic_string(permissions.workspace.as_str()),
        array(&permissions.env),
        array(&permissions.secret_env),
    )
}

// ---------- JSON-Schema subset ----------
//
// Supported keywords: type (string or array of strings), required,
// properties, additionalProperties (bool or schema), items, enum,
// const, minimum, maximum, minLength, maxLength, minItems,
// maxItems, plus title/description/default annotations (ignored).
// Any other keyword is rejected at spec-validation time so a
// handler never silently relies on unchecked constraints.

const SCHEMA_KEYWORDS: &[&str] = &[
    "type",
    "required",
    "properties",
    "additionalProperties",
    "items",
    "enum",
    "const",
    "minimum",
    "maximum",
    "minLength",
    "maxLength",
    "minItems",
    "maxItems",
    "title",
    "description",
    "default",
];
const SCHEMA_TYPES: &[&str] = &[
    "object", "array", "string", "number", "integer", "boolean", "null",
];

/// Check a schema itself only uses the supported subset.
pub fn validate_schema_subset(schema: &Value, path: &str) -> Vec<String> {
    let mut errors = Vec::new();
    let Some(obj) = schema.as_object() else {
        errors.push(format!("{path} must be an object"));
        return errors;
    };
    for key in obj.keys() {
        if !SCHEMA_KEYWORDS.contains(&key.as_str()) {
            errors.push(format!(
                "{path}: unsupported JSON-Schema keyword {key:?} (subset: {})",
                SCHEMA_KEYWORDS.join(", ")
            ));
        }
    }
    if let Some(t) = obj.get("type") {
        let types: Vec<&str> = match t {
            Value::String(s) => vec![s.as_str()],
            Value::Array(items) => items.iter().filter_map(|i| i.as_str()).collect(),
            _ => Vec::new(),
        };
        if types.is_empty() || types.iter().any(|t| !SCHEMA_TYPES.contains(t)) {
            errors.push(format!(
                "{path}.type must be one of {}",
                SCHEMA_TYPES.join("|")
            ));
        }
    }
    if let Some(req) = obj.get("required") {
        if !req
            .as_array()
            .is_some_and(|a| a.iter().all(|i| i.is_string()))
        {
            errors.push(format!("{path}.required must be an array of strings"));
        }
    }
    if let Some(props) = obj.get("properties") {
        match props.as_object() {
            Some(props) => {
                for (k, sub) in props {
                    errors.extend(validate_schema_subset(
                        sub,
                        &format!("{path}.properties.{k}"),
                    ));
                }
            }
            None => errors.push(format!("{path}.properties must be an object")),
        }
    }
    match obj.get("additionalProperties") {
        Some(Value::Bool(_)) | None => {}
        Some(sub) => errors.extend(validate_schema_subset(
            sub,
            &format!("{path}.additionalProperties"),
        )),
    }
    if let Some(items) = obj.get("items") {
        errors.extend(validate_schema_subset(items, &format!("{path}.items")));
    }
    for key in ["minimum", "maximum"] {
        if let Some(v) = obj.get(key) {
            if !v.is_number() {
                errors.push(format!("{path}.{key} must be a number"));
            }
        }
    }
    for key in ["minLength", "maxLength", "minItems", "maxItems"] {
        if let Some(v) = obj.get(key) {
            if v.as_u64().is_none() {
                errors.push(format!("{path}.{key} must be a non-negative integer"));
            }
        }
    }
    errors
}

fn type_matches(want: &str, value: &Value) -> bool {
    match want {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => {
            value.as_i64().is_some()
                || value.as_u64().is_some()
                || value
                    .as_f64()
                    .is_some_and(|f| f.fract() == 0.0 && f.is_finite())
        }
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        _ => false,
    }
}

/// Validate a value against the supported JSON-Schema subset.
/// Errors carry JSON-pointer-ish paths (`/field/0/name`).
pub fn validate_against_schema(schema: &Value, value: &Value) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();
    validate_value(schema, value, "", &mut errors);
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn validate_value(schema: &Value, value: &Value, path: &str, errors: &mut Vec<String>) {
    let Some(obj) = schema.as_object() else {
        return;
    };
    let at = if path.is_empty() { "/" } else { path };
    if let Some(c) = obj.get("const") {
        if c != value {
            errors.push(format!("{at} must equal {c}"));
        }
    }
    if let Some(variants) = obj.get("enum").and_then(|e| e.as_array()) {
        if !variants.iter().any(|v| v == value) {
            errors.push(format!("{at} must be one of {variants:?}"));
        }
    }
    if let Some(t) = obj.get("type") {
        let types: Vec<&str> = match t {
            Value::String(s) => vec![s.as_str()],
            Value::Array(items) => items.iter().filter_map(|i| i.as_str()).collect(),
            _ => Vec::new(),
        };
        if !types.is_empty() && !types.iter().any(|want| type_matches(want, value)) {
            errors.push(format!("{at} must be of type {}", types.join("|")));
            return;
        }
    }
    if let Some(n) = value.as_f64() {
        if let Some(min) = obj.get("minimum").and_then(|v| v.as_f64()) {
            if n < min {
                errors.push(format!("{at} must be >= {min}"));
            }
        }
        if let Some(max) = obj.get("maximum").and_then(|v| v.as_f64()) {
            if n > max {
                errors.push(format!("{at} must be <= {max}"));
            }
        }
    }
    if let Some(s) = value.as_str() {
        let len = s.chars().count() as u64;
        if let Some(min) = obj.get("minLength").and_then(|v| v.as_u64()) {
            if len < min {
                errors.push(format!("{at} length must be >= {min}"));
            }
        }
        if let Some(max) = obj.get("maxLength").and_then(|v| v.as_u64()) {
            if len > max {
                errors.push(format!("{at} length must be <= {max}"));
            }
        }
    }
    if let Some(items) = value.as_array() {
        let len = items.len() as u64;
        if let Some(min) = obj.get("minItems").and_then(|v| v.as_u64()) {
            if len < min {
                errors.push(format!("{at} must have at least {min} items"));
            }
        }
        if let Some(max) = obj.get("maxItems").and_then(|v| v.as_u64()) {
            if len > max {
                errors.push(format!("{at} must have at most {max} items"));
            }
        }
        if let Some(item_schema) = obj.get("items") {
            for (idx, item) in items.iter().enumerate() {
                validate_value(item_schema, item, &format!("{path}/{idx}"), errors);
            }
        }
    }
    if let Some(map) = value.as_object() {
        if let Some(required) = obj.get("required").and_then(|r| r.as_array()) {
            for req in required.iter().filter_map(|r| r.as_str()) {
                if !map.contains_key(req) {
                    errors.push(format!("{at} is missing required field {req:?}"));
                }
            }
        }
        let props = obj.get("properties").and_then(|p| p.as_object());
        for (k, v) in map {
            match props.and_then(|p| p.get(k)) {
                Some(sub) => validate_value(sub, v, &format!("{path}/{k}"), errors),
                None => match obj.get("additionalProperties") {
                    Some(Value::Bool(false)) => {
                        errors.push(format!("{at} has unexpected field {k:?}"));
                    }
                    Some(sub @ Value::Object(_)) => {
                        validate_value(sub, v, &format!("{path}/{k}"), errors)
                    }
                    _ => {}
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SAMPLE: &str = r#"
# comment
version = "1.2.0"
schema_version = 1
language = "python"
description = "Count words in text"
effect_class = "pure"
mutating = false
timeout_ms = 5000
tags = ["text", "count"]
retryable_error_classes = ["script_error"]
input_schema = '''
{"type":"object","required":["text"],"properties":{"text":{"type":"string","minLength":1}},"additionalProperties":false}
'''
output_schema = """
{"type":"object","required":["words"],"properties":{"words":{"type":"integer","minimum":0}}}
"""

[permissions]
network = false
workspace = "none"
env = ["MY_FLAG"]
secret_env = ["RAXOR_KEY=env:RAXOR_PROXY_KEY"]
"#;

    #[test]
    fn key_derivation() {
        let (key, ns, name) =
            handler_key_for_path("handlers/com.example/files/latest-file").unwrap();
        assert_eq!(key, "com.example.files.latest_file");
        assert_eq!(ns, "com.example.files");
        assert_eq!(name, "latest-file");
        assert!(handler_key_for_path("handlers/only-one").is_err());
        assert!(handler_key_for_path("handlers/UPPER/name").is_err());
        assert!(handler_key_for_path("other/a/b").is_err());
        assert_eq!(
            draft_handler_dir("com.example.files", "latest-file").unwrap(),
            "handlers/com.example.files/latest-file"
        );
        assert!(draft_handler_dir("../etc", "x").is_err());
        assert!(draft_handler_dir("com.example", "bad.name").is_err());
    }

    #[test]
    fn parse_handler_toml_ok_and_errors() {
        let spec = parse_handler_toml(SAMPLE, "handlers/com.example/text/word-count").unwrap();
        assert_eq!(spec.handler_key, "com.example.text.word_count");
        assert_eq!(spec.entry, "main.py");
        assert_eq!(spec.timeout_ms, Some(5000));
        assert_eq!(spec.permissions.env, vec!["MY_FLAG"]);
        assert_eq!(
            spec.permissions.secret_env,
            vec!["RAXOR_KEY=env:RAXOR_PROXY_KEY"]
        );
        assert_eq!(
            parse_secret_env_ref("RAXOR_KEY=env:RAXOR_PROXY_KEY").unwrap(),
            ("RAXOR_KEY".into(), "RAXOR_PROXY_KEY".into())
        );
        assert!(parse_secret_env_ref("X=literal").is_err());
        assert!(!spec.requires_approval());
        assert_eq!(spec.effective_timeout_ms(Some(1000)), 1000);
        assert_eq!(spec.effective_timeout_ms(None), 5000);

        // Entry/language mismatch, unknown field, bad bounds,
        // unsupported schema keyword: all collected.
        let bad = SAMPLE
            .replace(
                "language = \"python\"",
                "language = \"bash\"\nentry = \"main.py\"",
            )
            .replace("timeout_ms = 5000", "timeout_ms = 5\nbogus = 1")
            .replace("\"minLength\":1", "\"pattern\":\"x\"");
        let errs = parse_handler_toml(&bad, "handlers/com.example/text/word-count").unwrap_err();
        assert!(errs.iter().any(|e| e.contains("entry")), "{errs:?}");
        assert!(errs.iter().any(|e| e.contains("timeout_ms")), "{errs:?}");
        assert!(errs.iter().any(|e| e.contains("bogus")), "{errs:?}");
        assert!(errs.iter().any(|e| e.contains("pattern")), "{errs:?}");

        // Duplicate key + malformed TOML.
        assert!(parse_toml_subset("a = 1\na = 2\n").is_err());
        assert!(parse_toml_subset("a = \n").is_err());
        assert!(parse_toml_subset("[x]\na = [\"one\",\n \"two\"] # c\n").is_ok());
    }

    #[test]
    fn render_round_trip() {
        let text = render_handler_toml(
            "0.1.0",
            ScriptLanguage::Typescript,
            "Slugify \"text\"",
            EffectClass::LocalIdempotent,
            false,
            &json!({"type":"object","required":["text"]}),
            &json!({"type":"object"}),
            &["text".into()],
            &HandlerPermissions {
                network: true,
                workspace: WorkspacePermission::Read,
                env: vec!["FOO".into()],
                secret_env: vec!["RAXOR_KEY=env:RAXOR_PROXY_KEY".into()],
            },
        );
        let spec = parse_handler_toml(&text, "handlers/com.example/text/slugify").unwrap();
        assert_eq!(spec.language, ScriptLanguage::Typescript);
        assert_eq!(spec.entry, "main.ts");
        assert!(spec.permissions.network);
        assert_eq!(spec.permissions.workspace, WorkspacePermission::Read);
        assert_eq!(
            spec.permissions.secret_env,
            vec!["RAXOR_KEY=env:RAXOR_PROXY_KEY"]
        );
    }

    #[test]
    fn media_timeout_cap_allows_600s() {
        // Media handlers (TTS/ASR/render) may declare the full
        // 600s cap; one millisecond over is rejected at parse.
        let ok = SAMPLE.replace("timeout_ms = 5000", "timeout_ms = 600000");
        let spec = parse_handler_toml(&ok, "handlers/com.example/text/word-count").unwrap();
        assert_eq!(spec.effective_timeout_ms(None), 600_000);
        assert_eq!(spec.effective_timeout_ms(Some(600_000)), 600_000);
        let over = SAMPLE.replace("timeout_ms = 5000", "timeout_ms = 600001");
        assert!(parse_handler_toml(&over, "handlers/com.example/text/word-count").is_err());
    }

    #[test]
    fn schema_subset_validation() {
        let schema = json!({
            "type": "object",
            "required": ["name", "items"],
            "properties": {
                "name": {"type": "string", "minLength": 2, "maxLength": 5},
                "items": {"type": "array", "minItems": 1, "items": {"type": "integer", "minimum": 0, "maximum": 10}},
                "mode": {"enum": ["a", "b"]},
                "fixed": {"const": 42}
            },
            "additionalProperties": false
        });
        assert!(validate_against_schema(
            &schema,
            &json!({"name": "ab", "items": [1, 2], "mode": "a", "fixed": 42})
        )
        .is_ok());
        let errs = validate_against_schema(
            &schema,
            &json!({"name": "a", "items": [99], "mode": "z", "extra": 1}),
        )
        .unwrap_err();
        assert!(errs.len() >= 4, "{errs:?}");
        assert!(
            validate_schema_subset(&json!({"type": "object", "allOf": []}), "s")
                .iter()
                .any(|e| e.contains("allOf"))
        );
    }
}
