//! Distribution setup (docs/DISTRIBUTION.md): one declarative
//! config (`raxor.yaml`/`raxor.json`) + CLI + UI import that
//! registers skills / handlers / MCP apps / workflows from git
//! repos into a unified, conflict-aware registry.
//!
//! The unified index lives in `$RAXOR_LAKE_DIR/distribution.json`
//! and is the source of truth for distribution keys and
//! conflicts. Activation delegates to the existing registries:
//! handlers -> `handler_registry` (pending diff -> confirm pins
//! commit), MCP apps -> `mcp_apps` (`mcp-apps.json`,
//! pending_review -> confirm pins commit+hash). Skills and
//! workflows have no pre-existing registry on main, so v1 keeps
//! them here and materialises confirmed content under
//! `lake/skills/<name>/SKILL.md` / `lake/workflows/<name>.<ext>`.
//!
//! Key = kind + name + source_url + commit + content_hash.
//! Identical content dedupes; same kind+name from the same
//! source with new content is `changed`; same kind+name from a
//! different source with different content is a `conflict`,
//! parked with status `conflict` — never a silent overwrite.
//! Resolve explicitly: keep / replace / rename.
//!
//! Nothing activates without confirmation: apply parks
//! `pending_review` unless `--confirm` (CLI), `confirm: true`
//! (API/UI), or the source declares `trust: trusted` in the
//! operator's own config. Conflicts never auto-resolve, trusted
//! or not.
use crate::auth::AuthIdentity;
use crate::config::Config;
use crate::{handler_registry, mcp_apps, AppState};
use axum::{
    extract::{Extension, State},
    http::StatusCode,
    Json,
};
use raxor_core::now_rfc3339;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

const MAX_CONTENT_BYTES: usize = 256 * 1024;
const MAX_WALK_FILES: usize = 10_000;
const GIT_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Skill,
    Handler,
    Mcp,
    Workflow,
    Preset,
}
impl Kind {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "skill" | "skills" => Ok(Kind::Skill),
            "handler" | "handlers" | "tool" | "tools" => Ok(Kind::Handler),
            "mcp" | "mcp-app" | "mcp-apps" | "mcp_app" | "mcp_apps" => Ok(Kind::Mcp),
            "workflow" | "workflows" => Ok(Kind::Workflow),
            "preset" | "presets" => Ok(Kind::Preset),
            other => Err(format!(
                "unknown kind {other:?} (expected skill|handler|mcp|workflow|preset)"
            )),
        }
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            Kind::Skill => "skill",
            Kind::Handler => "handler",
            Kind::Mcp => "mcp",
            Kind::Workflow => "workflow",
            Kind::Preset => "preset",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SourceSpec {
    pub kind: Kind,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "ref")]
    pub ref_: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// `review` (default) parks pending_review; `trusted`
    /// auto-confirms non-conflicting entries from this source.
    #[serde(default = "default_trust")]
    pub trust: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Synthesised handler-pack companion spec (workflows /
    /// presets / app discovered alongside handlers): empty
    /// discovery is fine, not an error. Never serialised.
    #[serde(skip)]
    pub optional: bool,
}
fn default_trust() -> String {
    "review".into()
}
impl SourceSpec {
    fn validate(&self) -> Result<(), String> {
        handler_registry::validate_git_source(&self.url)?;
        if let Some(r) = &self.ref_ {
            if !is_sha(r) {
                handler_registry::validate_branch(r)?;
            }
        }
        if let Some(p) = &self.path {
            if p.starts_with('/') || p.split('/').any(|c| c == "..") {
                return Err(format!("source path {p:?} must be a relative subdir"));
            }
        }
        if !matches!(self.trust.as_str(), "review" | "trusted") {
            return Err(format!(
                "trust {:?} invalid (expected review|trusted)",
                self.trust
            ));
        }
        Ok(())
    }
    fn trusted(&self) -> bool {
        self.trust == "trusted"
    }
    /// Local path / `file://` sources canonicalise to an
    /// absolute path so clone/sync need no network and no cwd.
    fn normalized(mut self) -> Self {
        self.url = handler_registry::normalize_git_source(&self.url);
        self
    }
}
fn is_sha(s: &str) -> bool {
    (7..=40).contains(&s.len()) && s.chars().all(|c| c.is_ascii_hexdigit())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SourceRecord {
    pub kind: Kind,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "ref")]
    pub ref_: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default = "default_trust")]
    pub trust: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sync_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub kind: Kind,
    pub name: String,
    pub source_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ref: Option<String>,
    pub commit: String,
    pub content_hash: String,
    /// pending_review | active | disabled | conflict | removed
    pub status: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub description: String,
    /// Kind-specific payload: mcp command/args/env, handler key,
    /// skill/workflow content (capped) for materialisation.
    #[serde(default)]
    pub detail: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegate_note: Option<String>,
    pub first_seen_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Store {
    #[serde(default = "store_version")]
    pub version: u32,
    #[serde(default)]
    pub sources: Vec<SourceRecord>,
    #[serde(default)]
    pub entries: Vec<Entry>,
}
fn store_version() -> u32 {
    1
}
impl Default for Store {
    fn default() -> Self {
        Self {
            version: store_version(),
            sources: Vec::new(),
            entries: Vec::new(),
        }
    }
}

fn store_path(lake: &Path) -> PathBuf {
    lake.join("distribution.json")
}
pub fn load_store(lake: &Path) -> Store {
    std::fs::read_to_string(store_path(lake))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}
fn save_store(lake: &Path, store: &Store) -> Result<(), String> {
    std::fs::create_dir_all(lake).map_err(|e| e.to_string())?;
    let path = store_path(lake);
    let tmp = path.with_extension("json.tmp");
    std::fs::write(
        &tmp,
        serde_json::to_string_pretty(store).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    std::fs::rename(tmp, path).map_err(|e| e.to_string())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}

// ---------- config parsing (JSON + YAML subset) ----------

/// Parse a setup config: JSON, or the documented YAML subset
/// (indentation maps, `- ` lists, scalars, quoted strings,
/// comments — no anchors/flow style). Schema:
/// `{version?, sources: [{kind,url,ref?,path?,trust?,name?}]}`
/// plus shorthand `{skills|handlers|mcp|workflows|presets: [url|{url,…}]}`.
/// Sources may be remote git URLs, local paths, or `file://` URLs.
pub fn parse_setup_config(text: &str) -> Result<Vec<SourceSpec>, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("config is empty".into());
    }
    let value: Value = if trimmed.starts_with('{') {
        serde_json::from_str(trimmed).map_err(|e| format!("invalid JSON config: {e}"))?
    } else {
        yaml_to_value(text)?
    };
    normalize_config(&value)
}

fn normalize_config(v: &Value) -> Result<Vec<SourceSpec>, String> {
    let obj = v.as_object().ok_or(
        "config must be a mapping with `sources:` (or skills:/handlers:/mcp:/workflows:/presets:)",
    )?;
    let mut out: Vec<SourceSpec> = Vec::new();
    let mut push = |spec: SourceSpec| -> Result<(), String> {
        spec.validate()?;
        if !out.iter().any(|s: &SourceSpec| {
            s.kind == spec.kind && s.url == spec.url && s.ref_ == spec.ref_ && s.path == spec.path
        }) {
            out.push(spec);
        }
        Ok(())
    };
    if let Some(sources) = obj.get("sources") {
        let arr = sources.as_array().ok_or("`sources` must be a list")?;
        for (i, item) in arr.iter().enumerate() {
            push(spec_from_value(item, None).map_err(|e| format!("sources[{i}]: {e}"))?)?;
        }
    }
    for (key, kind) in [
        ("skills", Kind::Skill),
        ("handlers", Kind::Handler),
        ("tools", Kind::Handler),
        ("mcp", Kind::Mcp),
        ("mcp_apps", Kind::Mcp),
        ("workflows", Kind::Workflow),
        ("presets", Kind::Preset),
    ] {
        if let Some(list) = obj.get(key) {
            let arr = list
                .as_array()
                .ok_or_else(|| format!("`{key}` must be a list"))?;
            for (i, item) in arr.iter().enumerate() {
                push(spec_from_value(item, Some(kind)).map_err(|e| format!("{key}[{i}]: {e}"))?)?;
            }
        }
    }
    if out.is_empty() {
        return Err("config declares no sources".into());
    }
    Ok(out)
}

fn spec_from_value(v: &Value, kind_hint: Option<Kind>) -> Result<SourceSpec, String> {
    if let Some(url) = v.as_str() {
        let kind = kind_hint.ok_or("string source needs a kind (use the shorthand lists)")?;
        return Ok(SourceSpec {
            kind,
            url: url.trim().to_string(),
            ref_: None,
            path: None,
            trust: default_trust(),
            name: None,
            optional: false,
        }
        .normalized());
    }
    let o = v
        .as_object()
        .ok_or("source must be a URL string or a mapping")?;
    let kind = match o.get("kind").and_then(Value::as_str) {
        Some(k) => Kind::parse(k)?,
        None => kind_hint.ok_or("source.kind is required (skill|handler|mcp|workflow|preset)")?,
    };
    let url = o
        .get("url")
        .or_else(|| o.get("source"))
        .or_else(|| o.get("repo"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("source.url is required")?
        .to_string();
    let opt_str = |keys: &[&str]| -> Option<String> {
        keys.iter()
            .find_map(|k| o.get(*k).and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
    };
    Ok(SourceSpec {
        kind,
        url,
        ref_: opt_str(&["ref", "branch", "tag", "commit"]),
        path: opt_str(&["path", "subdir"]),
        trust: opt_str(&["trust"]).unwrap_or_else(default_trust),
        name: opt_str(&["name"]),
        optional: false,
    }
    .normalized())
}

/// Minimal YAML subset -> JSON value. Supports nested maps and
/// lists by indentation, `- key: value` list-of-maps, plain /
/// single- / double-quoted scalars, booleans, numbers, null and
/// `#` comments. Anything else is an error naming the line —
/// use JSON for full expressiveness.
pub fn yaml_to_value(text: &str) -> Result<Value, String> {
    #[derive(Debug)]
    struct Line {
        indent: usize,
        text: String,
        no: usize,
    }
    let mut lines: Vec<Line> = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        if raw.contains('\t') {
            return Err(format!("yaml line {}: tabs are not supported", i + 1));
        }
        let no_comment = strip_yaml_comment(raw);
        let trimmed = no_comment.trim_end();
        if trimmed.trim().is_empty() || trimmed.trim() == "---" {
            continue;
        }
        let indent = trimmed.len() - trimmed.trim_start().len();
        lines.push(Line {
            indent,
            text: trimmed.trim_start().to_string(),
            no: i + 1,
        });
    }
    if lines.is_empty() {
        return Err("config is empty".into());
    }
    fn parse_block(lines: &[Line], pos: &mut usize, indent: usize) -> Result<Value, String> {
        if *pos >= lines.len() {
            return Ok(Value::Null);
        }
        if lines[*pos].text.starts_with("- ") || lines[*pos].text == "-" {
            let mut arr = Vec::new();
            while *pos < lines.len()
                && lines[*pos].indent == indent
                && (lines[*pos].text.starts_with("- ") || lines[*pos].text == "-")
            {
                let rest = lines[*pos].text[1..].trim_start().to_string();
                let no = lines[*pos].no;
                if rest.is_empty() {
                    *pos += 1;
                    let child_indent = lines.get(*pos).map(|l| l.indent).unwrap_or(indent + 2);
                    arr.push(parse_block(lines, pos, child_indent)?);
                } else if let Some((k, v)) = split_yaml_kv(&rest) {
                    // `- key: value` opens a map whose remaining
                    // keys align under `key` (indent + 2).
                    let map_indent = indent + 2;
                    let mut map = Map::new();
                    *pos += 1;
                    let val = yaml_scalar_or_block(lines, pos, map_indent, v, no)?;
                    map.insert(k, val);
                    while *pos < lines.len() && lines[*pos].indent == map_indent {
                        let (k2, v2) = split_yaml_kv(&lines[*pos].text).ok_or_else(|| {
                            format!("yaml line {}: expected `key: value`", lines[*pos].no)
                        })?;
                        let no2 = lines[*pos].no;
                        *pos += 1;
                        let val2 = yaml_scalar_or_block(lines, pos, map_indent, v2, no2)?;
                        map.insert(k2, val2);
                    }
                    arr.push(Value::Object(map));
                } else {
                    *pos += 1;
                    arr.push(yaml_scalar(&rest));
                }
            }
            Ok(Value::Array(arr))
        } else {
            let mut map = Map::new();
            while *pos < lines.len() && lines[*pos].indent == indent {
                let (k, v) = split_yaml_kv(&lines[*pos].text).ok_or_else(|| {
                    format!("yaml line {}: expected `key: value`", lines[*pos].no)
                })?;
                let no = lines[*pos].no;
                *pos += 1;
                let val = yaml_scalar_or_block(lines, pos, indent, v, no)?;
                map.insert(k, val);
            }
            Ok(Value::Object(map))
        }
    }
    fn yaml_scalar_or_block(
        lines: &[Line],
        pos: &mut usize,
        parent_indent: usize,
        inline: Option<String>,
        _no: usize,
    ) -> Result<Value, String> {
        match inline {
            Some(s) if !s.is_empty() => Ok(yaml_scalar(&s)),
            _ => {
                if *pos < lines.len() && lines[*pos].indent > parent_indent {
                    let child = lines[*pos].indent;
                    parse_block(lines, pos, child)
                } else if *pos < lines.len()
                    && lines[*pos].indent == parent_indent
                    && (lines[*pos].text.starts_with("- ") || lines[*pos].text == "-")
                {
                    // YAML allows the list under a key at the
                    // key's own indentation.
                    parse_block(lines, pos, parent_indent)
                } else {
                    Ok(Value::Null)
                }
            }
        }
    }
    let mut pos = 0;
    let value = parse_block(&lines, &mut pos, lines[0].indent)?;
    if pos < lines.len() {
        return Err(format!(
            "yaml line {}: unexpected indentation/content",
            lines[pos].no
        ));
    }
    Ok(value)
}

fn strip_yaml_comment(raw: &str) -> String {
    let mut in_single = false;
    let mut in_double = false;
    let bytes: Vec<char> = raw.chars().collect();
    for (i, c) in bytes.iter().enumerate() {
        match c {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '#' if !in_single && !in_double && (i == 0 || bytes[i - 1] == ' ') => {
                return bytes[..i].iter().collect();
            }
            _ => {}
        }
    }
    raw.to_string()
}

/// `key: value` / `key:` -> (key, Some(value)|None). Plain
/// scalars containing `:` (URLs) only split on `: `.
fn split_yaml_kv(text: &str) -> Option<(String, Option<String>)> {
    let (k, rest) = text.split_once(':')?;
    if k.is_empty()
        || !k
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        return None;
    }
    if rest.is_empty() {
        return Some((k.to_string(), None));
    }
    let v = rest.strip_prefix(' ')?.trim();
    Some((k.to_string(), Some(v.to_string())))
}

fn yaml_scalar(s: &str) -> Value {
    let s = s.trim();
    if (s.starts_with('"') && s.ends_with('"') && s.len() >= 2)
        || (s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2)
    {
        let inner = &s[1..s.len() - 1];
        return json!(if s.starts_with('"') {
            inner.replace("\\\"", "\"").replace("\\\\", "\\")
        } else {
            inner.replace("''", "'")
        });
    }
    match s {
        "true" | "True" => json!(true),
        "false" | "False" => json!(false),
        "null" | "Null" | "~" | "" => Value::Null,
        _ => s
            .parse::<i64>()
            .map(|n| json!(n))
            .unwrap_or_else(|_| json!(s)),
    }
}

// ---------- discovery ----------

#[derive(Clone, Debug)]
pub struct Discovered {
    pub name: String,
    pub path: String,
    pub content_hash: String,
    pub description: String,
    pub detail: Value,
}

fn walk_files(root: &Path, max_depth: usize) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if out.len() >= MAX_WALK_FILES {
            break;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let name = e.file_name().to_string_lossy().to_string();
            if matches!(name.as_str(), ".git" | "node_modules" | "target") {
                continue;
            }
            let path = e.path();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() && depth < max_depth {
                stack.push((path, depth + 1));
            } else if ft.is_file() {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

fn rel(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn frontmatter_field(text: &str, field: &str) -> Option<String> {
    let mut lines = text.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    for line in lines {
        if line.trim() == "---" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.trim() == field {
                return Some(v.trim().trim_matches('"').trim_matches('\'').to_string());
            }
        }
    }
    None
}

fn discover_skills(root: &Path) -> Vec<Discovered> {
    let mut out = Vec::new();
    for file in walk_files(root, 4) {
        if file.file_name().and_then(|n| n.to_str()) != Some("SKILL.md") {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&file) else {
            continue;
        };
        let parent_name = file
            .parent()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let name = frontmatter_field(&content, "name")
            .filter(|n| !n.is_empty())
            .unwrap_or(parent_name);
        if name.is_empty() || name == "." {
            continue;
        }
        out.push(Discovered {
            description: frontmatter_field(&content, "description").unwrap_or_default(),
            content_hash: sha256_hex(content.as_bytes()),
            path: rel(root, &file),
            detail: json!({"content": truncate_str(&content, MAX_CONTENT_BYTES)}),
            name,
        });
    }
    dedupe_discovered(out)
}

fn discover_workflows(root: &Path) -> Vec<Discovered> {
    let mut out = Vec::new();
    for file in walk_files(root, 4) {
        let rel_path = rel(root, &file);
        let ext = file
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let in_workflows_dir =
            rel_path.starts_with("workflows/") || rel_path.contains("/workflows/");
        let named = matches!(
            file.file_name().and_then(|n| n.to_str()),
            Some("workflow.json" | "workflow.yaml" | "workflow.yml" | "workflow.petri")
        );
        if !(named
            || (in_workflows_dir
                && matches!(ext.as_str(), "json" | "yaml" | "yml" | "petri" | "dsl")))
        {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&file) else {
            continue;
        };
        let stem = if named {
            file.parent()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default()
        } else {
            file.file_stem()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default()
        };
        let (name, description) = if ext == "dsl" {
            // `workflow <name> {` names the template.
            let dsl_name = content
                .lines()
                .find_map(|l| {
                    l.trim()
                        .strip_prefix("workflow ")
                        .and_then(|r| r.split_whitespace().next())
                        .map(|n| n.trim_end_matches('{').to_string())
                })
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| stem.clone());
            (dsl_name, String::new())
        } else if ext == "json" {
            let v: Value = serde_json::from_str(&content).unwrap_or(Value::Null);
            (
                v["name"].as_str().unwrap_or(&stem).to_string(),
                v["description"].as_str().unwrap_or("").to_string(),
            )
        } else {
            (stem, String::new())
        };
        if name.is_empty() {
            continue;
        }
        out.push(Discovered {
            content_hash: sha256_hex(content.as_bytes()),
            path: rel_path,
            description,
            detail: json!({"content": truncate_str(&content, MAX_CONTENT_BYTES),
                           "ext": ext}),
            name,
        });
    }
    dedupe_discovered(out)
}

/// Handler-pack presets: `presets/*.{json,yaml,yml,toml}`
/// (name from JSON `name`/`id`, else file stem).
fn discover_presets(root: &Path) -> Vec<Discovered> {
    let mut out = Vec::new();
    for file in walk_files(root, 4) {
        let rel_path = rel(root, &file);
        let ext = file
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let in_presets = rel_path.starts_with("presets/") || rel_path.contains("/presets/");
        if !in_presets || !matches!(ext.as_str(), "json" | "yaml" | "yml" | "toml") {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&file) else {
            continue;
        };
        let stem = file
            .file_stem()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let (name, description) = if ext == "json" {
            let v: Value = serde_json::from_str(&content).unwrap_or(Value::Null);
            (
                v["name"]
                    .as_str()
                    .or_else(|| v["id"].as_str())
                    .unwrap_or(&stem)
                    .to_string(),
                v["description"].as_str().unwrap_or("").to_string(),
            )
        } else {
            (stem, String::new())
        };
        if name.is_empty() {
            continue;
        }
        out.push(Discovered {
            content_hash: sha256_hex(content.as_bytes()),
            path: rel_path,
            description,
            detail: json!({"content": truncate_str(&content, MAX_CONTENT_BYTES),
                           "ext": ext}),
            name,
        });
    }
    dedupe_discovered(out)
}

fn discover_mcp(root: &Path) -> Vec<Discovered> {
    mcp_apps::discover_in(root)
        .into_iter()
        .map(|app| Discovered {
            name: app.id.clone(),
            path: app
                .repo_path
                .clone()
                .unwrap_or_else(|| root.display().to_string()),
            content_hash: app.source_hash.clone().unwrap_or_default(),
            description: app.name.clone(),
            detail: json!({
                "id": app.id, "name": app.name, "command": app.command,
                "args": app.args,
                "env": app.env.iter().cloned().collect::<BTreeMap<_, _>>(),
                "repo_path": app.repo_path, "commit": app.commit,
                "source_hash": app.source_hash,
            }),
        })
        .collect()
}

fn dedupe_discovered(items: Vec<Discovered>) -> Vec<Discovered> {
    let mut seen = std::collections::HashSet::new();
    items
        .into_iter()
        .filter(|d| seen.insert((d.name.clone(), d.content_hash.clone())))
        .collect()
}

fn truncate_str(s: &str, max: usize) -> String {
    if s.len() <= max {
        s.to_string()
    } else {
        s.chars().take(max).collect()
    }
}

/// Clone/fetch a source into the lake cache and check out the
/// requested ref (default branch HEAD). Local directories that
/// are not git repos are used in place with commit
/// `working-tree` (skills/workflows/mcp only).
async fn fetch_source(lake: &Path, spec: &SourceSpec) -> Result<(String, PathBuf), String> {
    let normalized = handler_registry::normalize_git_source(&spec.url);
    let local = Path::new(&normalized);
    if local.is_dir() && !local.join(".git").exists() {
        return Ok(("working-tree".into(), local.to_path_buf()));
    }
    let key = sha256_hex(spec.url.as_bytes());
    let dir = lake
        .join("distribution-cache")
        .join(&key[..16])
        .join("repo");
    if dir.join(".git").exists() {
        let out =
            handler_registry::git(Some(&dir), &["fetch", "--tags", "origin"], GIT_TIMEOUT).await?;
        if !out.success {
            return Err(format!("git fetch {} failed: {}", spec.url, out.stderr));
        }
    } else {
        if let Some(parent) = dir.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let out = handler_registry::git(
            None,
            &[
                "clone",
                "--no-checkout",
                "--",
                &spec.url,
                &dir.to_string_lossy(),
            ],
            GIT_TIMEOUT,
        )
        .await?;
        if !out.success {
            return Err(format!("git clone {} failed: {}", spec.url, out.stderr));
        }
    }
    // Resolve the target commit: explicit ref (branch/tag/sha),
    // else origin HEAD.
    let target = match &spec.ref_ {
        Some(r) => {
            let candidates = [
                r.clone(),
                format!("refs/remotes/origin/{r}"),
                format!("refs/tags/{r}"),
            ];
            let mut found = String::new();
            for c in &candidates {
                let out = handler_registry::git(
                    Some(&dir),
                    &["rev-parse", "--verify", "-q", &format!("{c}^{{commit}}")],
                    GIT_TIMEOUT,
                )
                .await?;
                if out.success && !out.stdout.trim().is_empty() {
                    found = out.stdout.trim().to_string();
                    break;
                }
            }
            if found.is_empty() {
                return Err(format!("ref {r:?} not found in {}", spec.url));
            }
            found
        }
        None => {
            let out = handler_registry::git(
                Some(&dir),
                &[
                    "rev-parse",
                    "--verify",
                    "-q",
                    "refs/remotes/origin/HEAD^{commit}",
                ],
                GIT_TIMEOUT,
            )
            .await?;
            if out.success && !out.stdout.trim().is_empty() {
                out.stdout.trim().to_string()
            } else {
                let out = handler_registry::git(
                    Some(&dir),
                    &["rev-parse", "--verify", "-q", "HEAD^{commit}"],
                    GIT_TIMEOUT,
                )
                .await?;
                out.stdout.trim().to_string()
            }
        }
    };
    if target.is_empty() {
        return Err(format!("source {} has no commits", spec.url));
    }
    let out = handler_registry::git(Some(&dir), &["checkout", "-f", &target], GIT_TIMEOUT).await?;
    if !out.success {
        return Err(format!("git checkout {target} failed: {}", out.stderr));
    }
    Ok((target, dir))
}

async fn discover_source(
    lake: &Path,
    spec: &SourceSpec,
) -> Result<(String, Vec<Discovered>), String> {
    let (commit, dir) = fetch_source(lake, spec).await?;
    let root = match &spec.path {
        Some(p) => dir.join(p),
        None => dir.clone(),
    };
    if !root.is_dir() {
        return Err(format!(
            "source {}: path {:?} not found at {commit}",
            spec.url,
            spec.path.as_deref().unwrap_or("")
        ));
    }
    let items = match spec.kind {
        Kind::Skill => discover_skills(&root),
        Kind::Workflow => discover_workflows(&root),
        Kind::Preset => discover_presets(&root),
        Kind::Mcp => discover_mcp(&root),
        Kind::Handler => {
            if commit == "working-tree" {
                return Err("handler sources must be git repos (pinned commit required)".into());
            }
            let handlers = handler_registry::discover_handlers(&dir, &commit)
                .await
                .map_err(|errors| format!("handler discovery failed: {}", errors.join("; ")))?;
            handlers
                .into_iter()
                .filter(|h| {
                    spec.path
                        .as_deref()
                        .is_none_or(|p| h.spec.path.starts_with(p.trim_end_matches('/')))
                })
                .map(|h| Discovered {
                    name: h.spec.handler_key.clone(),
                    path: h.spec.path.clone(),
                    content_hash: h.source_hash.clone(),
                    description: h.spec.description.clone(),
                    detail: json!({
                        "handler_key": h.spec.handler_key,
                        "namespace": h.spec.namespace,
                        "version": h.spec.version,
                    }),
                })
                .collect()
        }
    };
    if items.is_empty() && !spec.optional {
        return Err(format!(
            "no {} entries discovered in {} (path {:?})",
            spec.kind.as_str(),
            spec.url,
            spec.path.as_deref().unwrap_or(".")
        ));
    }
    Ok((commit, items))
}

// ---------- plan / apply ----------

#[derive(Clone, Debug, Serialize)]
pub struct PlanItem {
    /// new | changed | conflict | unchanged | removed
    pub action: String,
    pub kind: Kind,
    pub name: String,
    pub source_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_ref: Option<String>,
    pub commit: String,
    pub content_hash: String,
    pub path: String,
    pub description: String,
    #[serde(skip)]
    pub detail: Value,
    #[serde(skip)]
    pub trusted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub existing: Option<Value>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Plan {
    pub items: Vec<PlanItem>,
    pub sources: Vec<Value>,
    pub counts: BTreeMap<String, usize>,
}

fn entry_summary(e: &Entry) -> Value {
    json!({
        "kind": e.kind, "name": e.name, "source_url": e.source_url,
        "source_ref": e.source_ref, "commit": e.commit,
        "content_hash": e.content_hash, "status": e.status,
        "path": e.path, "description": e.description,
        "delegate_note": e.delegate_note,
        "first_seen_at": e.first_seen_at, "updated_at": e.updated_at,
    })
}

/// Expand handler-pack sources: a handlers repo also carries
/// `workflows/`, `presets/`, and an MCP `app/` — registering
/// `--handlers <repo>` (local path, `file://`, or URL) discovers
/// all of them in one setup, each pending_review/confirm-pinned
/// like any other entry. Companions are optional (absent dirs
/// are fine) and dedupe against explicit specs for the same repo.
pub fn expand_handler_packs(specs: &[SourceSpec]) -> Vec<SourceSpec> {
    let mut out: Vec<SourceSpec> = specs.iter().cloned().map(|s| s.normalized()).collect();
    for spec in specs {
        if spec.kind != Kind::Handler {
            continue;
        }
        for kind in [Kind::Workflow, Kind::Preset, Kind::Mcp] {
            let companion = SourceSpec {
                kind,
                url: handler_registry::normalize_git_source(&spec.url),
                ref_: spec.ref_.clone(),
                path: spec.path.clone(),
                trust: spec.trust.clone(),
                name: None,
                optional: true,
            };
            if !out.iter().any(|s| {
                s.kind == companion.kind
                    && s.url == companion.url
                    && s.ref_ == companion.ref_
                    && s.path == companion.path
            }) {
                out.push(companion);
            }
        }
    }
    out
}

pub async fn plan_setup(state: &AppState, specs: &[SourceSpec]) -> Result<Plan, String> {
    let store = load_store(&state.cfg.lake_dir);
    let expanded = expand_handler_packs(specs);
    let mut items: Vec<PlanItem> = Vec::new();
    let mut sources = Vec::new();
    for spec in &expanded {
        spec.validate()?;
        let (commit, discovered) = discover_source(&state.cfg.lake_dir, spec).await?;
        sources.push(json!({
            "kind": spec.kind, "url": spec.url, "ref": spec.ref_,
            "path": spec.path, "trust": spec.trust, "commit": commit,
            "discovered": discovered.len(),
        }));
        for d in &discovered {
            let same_name: Vec<&Entry> = store
                .entries
                .iter()
                .filter(|e| e.kind == spec.kind && e.name == d.name && e.status != "removed")
                .collect();
            // Identical content already registered (any source)
            // dedupes; same source + new content is a change;
            // different source + different content conflicts.
            let (action, existing) =
                if let Some(e) = same_name.iter().find(|e| e.content_hash == d.content_hash) {
                    ("unchanged", Some(entry_summary(e)))
                } else if let Some(e) = same_name
                    .iter()
                    .find(|e| e.source_url == spec.url && e.status != "conflict")
                {
                    ("changed", Some(entry_summary(e)))
                } else if let Some(e) = same_name.iter().find(|e| e.status != "conflict") {
                    ("conflict", Some(entry_summary(e)))
                } else {
                    ("new", None)
                };
            items.push(PlanItem {
                action: action.into(),
                kind: spec.kind,
                name: d.name.clone(),
                source_url: spec.url.clone(),
                source_ref: spec.ref_.clone(),
                commit: commit.clone(),
                content_hash: d.content_hash.clone(),
                path: d.path.clone(),
                description: d.description.clone(),
                detail: d.detail.clone(),
                trusted: spec.trusted(),
                existing,
            });
        }
        // Entries from this source that vanished upstream.
        for e in &store.entries {
            if e.kind == spec.kind
                && e.source_url == spec.url
                && e.status != "removed"
                && e.status != "conflict"
                && !discovered.iter().any(|d| d.name == e.name)
            {
                items.push(PlanItem {
                    action: "removed".into(),
                    kind: e.kind,
                    name: e.name.clone(),
                    source_url: e.source_url.clone(),
                    source_ref: e.source_ref.clone(),
                    commit: e.commit.clone(),
                    content_hash: e.content_hash.clone(),
                    path: e.path.clone(),
                    description: e.description.clone(),
                    detail: Value::Null,
                    trusted: spec.trusted(),
                    existing: Some(entry_summary(e)),
                });
            }
        }
    }
    let mut counts = BTreeMap::new();
    for item in &items {
        *counts.entry(item.action.clone()).or_insert(0) += 1;
    }
    Ok(Plan {
        items,
        sources,
        counts,
    })
}

fn plan_json(plan: &Plan, applied: bool) -> Value {
    json!({
        "applied": applied,
        "counts": plan.counts,
        "sources": plan.sources,
        "items": plan.items.iter().map(|i| json!({
            "action": i.action, "kind": i.kind, "name": i.name,
            "source_url": i.source_url, "source_ref": i.source_ref,
            "commit": i.commit, "content_hash": i.content_hash,
            "path": i.path, "description": i.description,
            "existing": i.existing,
        })).collect::<Vec<_>>(),
    })
}

/// Apply a plan: park/activate entries, record sources, run
/// delegate activation for confirmed entries. Conflicts park as
/// `conflict` regardless of confirm/trust.
pub async fn apply_plan(
    state: &AppState,
    owner_id: &str,
    specs: &[SourceSpec],
    plan: &Plan,
    confirm: bool,
) -> Result<Value, String> {
    let lake = state.cfg.lake_dir.clone();
    let mut store = load_store(&lake);
    let now = now_rfc3339();
    let mut results = Vec::new();
    let specs: Vec<SourceSpec> = specs.iter().cloned().map(|s| s.normalized()).collect();
    for spec in &specs {
        let commit = plan
            .sources
            .iter()
            .find(|s| {
                s["kind"].as_str() == Some(spec.kind.as_str())
                    && s["url"].as_str() == Some(spec.url.as_str())
            })
            .and_then(|s| s["commit"].as_str().map(String::from));
        if let Some(rec) = store.sources.iter_mut().find(|r| {
            r.kind == spec.kind && r.url == spec.url && r.ref_ == spec.ref_ && r.path == spec.path
        }) {
            rec.trust = spec.trust.clone();
            rec.commit = commit;
            rec.last_sync_at = Some(now.clone());
            rec.last_error = None;
        } else {
            store.sources.push(SourceRecord {
                kind: spec.kind,
                url: spec.url.clone(),
                ref_: spec.ref_.clone(),
                path: spec.path.clone(),
                trust: spec.trust.clone(),
                commit,
                last_sync_at: Some(now.clone()),
                last_error: None,
            });
        }
    }
    for item in &plan.items {
        let activate = confirm || item.trusted;
        let mut note: Option<String> = None;
        match item.action.as_str() {
            "unchanged" => {}
            "removed" => {
                if let Some(e) = store.entries.iter_mut().find(|e| {
                    e.kind == item.kind
                        && e.name == item.name
                        && e.source_url == item.source_url
                        && e.status != "removed"
                }) {
                    e.status = "removed".into();
                    e.updated_at = now.clone();
                    let entry = e.clone();
                    note = deactivate_delegate(state, owner_id, &store, &entry)
                        .await
                        .err();
                }
            }
            "new" | "changed" | "conflict" => {
                let status = if item.action == "conflict" {
                    "conflict"
                } else if activate {
                    "active"
                } else {
                    "pending_review"
                };
                // Re-applying the same conflict dedupes on the
                // full key instead of stacking copies.
                let idx = store.entries.iter().position(|e| {
                    e.kind == item.kind
                        && e.name == item.name
                        && e.source_url == item.source_url
                        && e.commit == item.commit
                        && e.content_hash == item.content_hash
                });
                let entry = Entry {
                    kind: item.kind,
                    name: item.name.clone(),
                    source_url: item.source_url.clone(),
                    source_ref: item.source_ref.clone(),
                    commit: item.commit.clone(),
                    content_hash: item.content_hash.clone(),
                    status: status.into(),
                    path: item.path.clone(),
                    description: item.description.clone(),
                    detail: item.detail.clone(),
                    delegate_note: None,
                    first_seen_at: idx
                        .map(|i| store.entries[i].first_seen_at.clone())
                        .unwrap_or_else(|| now.clone()),
                    updated_at: now.clone(),
                };
                match idx {
                    Some(i) => store.entries[i] = entry.clone(),
                    None => {
                        // `changed` supersedes the same-source
                        // entry in place (key moves to the new
                        // commit/hash; history is the source repo).
                        if item.action == "changed" {
                            if let Some(old) = store.entries.iter_mut().find(|e| {
                                e.kind == item.kind
                                    && e.name == item.name
                                    && e.source_url == item.source_url
                                    && e.status != "conflict"
                                    && e.status != "removed"
                            }) {
                                *old = entry.clone();
                            } else {
                                store.entries.push(entry.clone());
                            }
                        } else {
                            store.entries.push(entry.clone());
                        }
                    }
                }
                if status == "active" {
                    match activate_delegate(state, owner_id, &entry).await {
                        Ok(n) => note = Some(n),
                        Err(e) => {
                            // Activation failed: stay pending,
                            // never claim active.
                            if let Some(stored) = store.entries.iter_mut().find(|x| {
                                x.kind == entry.kind
                                    && x.name == entry.name
                                    && x.source_url == entry.source_url
                                    && x.content_hash == entry.content_hash
                            }) {
                                stored.status = "pending_review".into();
                                stored.delegate_note = Some(e.clone());
                            }
                            note = Some(format!("activation failed: {e}"));
                        }
                    }
                } else if status == "pending_review" {
                    // Park in the delegate registry too (MCP), so
                    // its own pending_review list agrees.
                    let _ = park_delegate(state, &entry).await;
                }
                if let Some(n) = &note {
                    if let Some(stored) = store.entries.iter_mut().find(|x| {
                        x.kind == entry.kind
                            && x.name == entry.name
                            && x.source_url == entry.source_url
                            && x.content_hash == entry.content_hash
                    }) {
                        if stored.delegate_note.is_none() {
                            stored.delegate_note = Some(n.clone());
                        }
                    }
                }
            }
            _ => {}
        }
        results.push(json!({
            "action": item.action, "kind": item.kind, "name": item.name,
            "source_url": item.source_url, "commit": item.commit,
            "content_hash": item.content_hash, "note": note,
        }));
    }
    save_store(&lake, &store)?;
    let mut out = plan_json(plan, true);
    out["results"] = json!(results);
    out["entries"] = json!(store.entries.iter().map(entry_summary).collect::<Vec<_>>());
    Ok(out)
}

// ---------- delegate activation ----------

fn identity(owner_id: &str) -> Option<Extension<AuthIdentity>> {
    Some(Extension(AuthIdentity {
        key_id: owner_id.to_string(),
        scopes: vec![
            "read".into(),
            "run".into(),
            "approve".into(),
            "admin".into(),
        ],
    }))
}

async fn api_body(result: crate::routes::ApiResult) -> Result<Value, String> {
    match result {
        Ok(resp) => {
            let status = resp.status();
            let bytes = axum::body::to_bytes(resp.into_body(), 8 << 20)
                .await
                .map_err(|e| e.to_string())?;
            let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            if status.is_success() {
                Ok(v)
            } else {
                Err(v["error"]
                    .as_str()
                    .unwrap_or("delegate request failed")
                    .to_string())
            }
        }
        Err(e) => Err(e.1),
    }
}

async fn park_delegate(state: &AppState, entry: &Entry) -> Result<(), String> {
    if entry.kind == Kind::Mcp {
        mcp_apps::upsert_distribution_app(state, &entry.detail, "pending_review", &entry.commit)?;
    }
    Ok(())
}

async fn activate_delegate(
    state: &AppState,
    owner_id: &str,
    entry: &Entry,
) -> Result<String, String> {
    match entry.kind {
        Kind::Mcp => {
            mcp_apps::upsert_distribution_app(state, &entry.detail, "active", &entry.commit)?;
            Ok(format!(
                "MCP app '{}' active in mcp-apps registry (pinned {})",
                entry.name,
                short(&entry.commit)
            ))
        }
        Kind::Handler => activate_handler_repo(state, owner_id, entry).await,
        Kind::Workflow if entry.detail["ext"].as_str() == Some("dsl") => {
            // A DSL workflow in a handler pack becomes a real
            // published template on confirm (revision-reuse by
            // name), so `/r[name]` runs it after setup. Handler
            // entries from the same pack must confirm first —
            // publish validation pins against the current
            // registry and fails honestly otherwise.
            let path = materialise(state, entry)?;
            let source = entry.detail["content"]
                .as_str()
                .ok_or("workflow entry has no stored DSL content")?;
            let published = api_body(
                crate::dsl_api::publish_dsl(
                    State(state.clone()),
                    identity(owner_id),
                    Json(json!({"source": source, "publish": true})),
                )
                .await,
            )
            .await?;
            Ok(format!(
                "materialised {} and published template {} revision {}",
                path.display(),
                published["name"].as_str().unwrap_or(&entry.name),
                published["revision"]["revision"].as_i64().unwrap_or(0)
            ))
        }
        Kind::Skill | Kind::Workflow | Kind::Preset => {
            let path = materialise(state, entry)?;
            Ok(format!("materialised {}", path.display()))
        }
    }
}

async fn deactivate_delegate(
    state: &AppState,
    owner_id: &str,
    store: &Store,
    entry: &Entry,
) -> Result<String, String> {
    match entry.kind {
        Kind::Mcp => {
            mcp_apps::set_distribution_app_status(state, &entry.name, "disabled")?;
            Ok(format!("MCP app '{}' disabled", entry.name))
        }
        Kind::Handler => {
            // Archiving the repo is too broad while other
            // distribution entries from it stay active.
            let others_active = store.entries.iter().any(|e| {
                e.kind == Kind::Handler
                    && e.source_url == entry.source_url
                    && e.name != entry.name
                    && e.status == "active"
            });
            if others_active {
                return Ok("handler repo left active: other distribution handlers use it".into());
            }
            archive_handler_repo(state, owner_id, entry).await
        }
        Kind::Skill | Kind::Workflow | Kind::Preset => Ok("distribution entry disabled".into()),
    }
}

fn short(s: &str) -> &str {
    &s[..s.len().min(12)]
}

fn materialise(state: &AppState, entry: &Entry) -> Result<PathBuf, String> {
    let content = entry.detail["content"]
        .as_str()
        .ok_or("entry has no stored content to materialise")?;
    let safe: String = entry
        .name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let path = match entry.kind {
        Kind::Skill => state
            .cfg
            .lake_dir
            .join("skills")
            .join(&safe)
            .join("SKILL.md"),
        Kind::Preset => {
            let ext = entry.detail["ext"].as_str().unwrap_or("json");
            state
                .cfg
                .lake_dir
                .join("presets")
                .join(format!("{safe}.{ext}"))
        }
        _ => {
            let ext = entry.detail["ext"].as_str().unwrap_or("json");
            state
                .cfg
                .lake_dir
                .join("workflows")
                .join(format!("{safe}.{ext}"))
        }
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, content).map_err(|e| e.to_string())?;
    Ok(path)
}

async fn handler_repo_row(
    state: &AppState,
    owner_id: &str,
    entry: &Entry,
) -> Result<Option<Value>, String> {
    crate::db::fetch_one(
        &state.pool,
        "SELECT * FROM handler_repos WHERE source = ? \
         AND (owner_id = ? OR owner_id = 'system') AND status != 'archived' \
         ORDER BY created_at DESC LIMIT 1",
        &[json!(entry.source_url), json!(owner_id)],
    )
    .await
    .map_err(|e| e.to_string())
}

/// Reuse the handler registry: add (clone+discover+pending diff)
/// or sync, then confirm the exact pinned commit. If the repo's
/// candidate is not the distribution commit (e.g. ref is a sha
/// behind the branch head), fail honestly and stay pending.
async fn activate_handler_repo(
    state: &AppState,
    owner_id: &str,
    entry: &Entry,
) -> Result<String, String> {
    let mut row = handler_repo_row(state, owner_id, entry).await?;
    if row.is_none() {
        let branch = entry.source_ref.clone().filter(|r| !is_sha(r));
        let created = api_body(
            handler_registry::create_repo(
                State(state.clone()),
                identity(owner_id),
                Json(json!({"source": entry.source_url, "branch": branch})),
            )
            .await,
        )
        .await?;
        if created["status"].as_str() == Some("error") {
            return Err(created["last_error"]
                .as_str()
                .unwrap_or("handler repo creation failed")
                .to_string());
        }
        row = handler_repo_row(state, owner_id, entry).await?;
    }
    let row = row.ok_or("handler repo not found after create")?;
    let id = row["id"].as_str().unwrap_or_default().to_string();
    if row["current_commit"].as_str() == Some(entry.commit.as_str()) {
        return Ok(format!(
            "handler repo already active at {}",
            short(&entry.commit)
        ));
    }
    if row["pending_commit"].as_str() != Some(entry.commit.as_str()) {
        let _ = api_body(
            handler_registry::sync_repo(
                State(state.clone()),
                identity(owner_id),
                axum::extract::Path(id.clone()),
            )
            .await,
        )
        .await;
    }
    let row = handler_repo_row(state, owner_id, entry)
        .await?
        .ok_or("handler repo vanished")?;
    if row["current_commit"].as_str() == Some(entry.commit.as_str()) {
        return Ok(format!("handler repo active at {}", short(&entry.commit)));
    }
    if row["pending_commit"].as_str() != Some(entry.commit.as_str()) {
        return Err(format!(
            "handler repo candidate {} != distribution pin {}; \
             confirm/sync it in the Handlers card",
            row["pending_commit"].as_str().unwrap_or("none"),
            short(&entry.commit)
        ));
    }
    let confirmed = api_body(
        handler_registry::confirm_repo(
            State(state.clone()),
            identity(owner_id),
            axum::extract::Path(id),
            Some(Json(json!({"commit_sha": entry.commit}))),
        )
        .await,
    )
    .await?;
    if confirmed["status"].as_str() == Some("active") {
        Ok(format!(
            "handler repo confirmed+ pinned at {}",
            short(&entry.commit)
        ))
    } else {
        Err(format!(
            "handler confirm left status {:?}",
            confirmed["status"].as_str().unwrap_or("?")
        ))
    }
}

async fn archive_handler_repo(
    state: &AppState,
    owner_id: &str,
    entry: &Entry,
) -> Result<String, String> {
    let Some(row) = handler_repo_row(state, owner_id, entry).await? else {
        return Ok("no handler repo to archive".into());
    };
    if row["id"].as_str() == Some(handler_registry::LOCAL_REPO_ID) {
        return Ok("local handler registry cannot be archived".into());
    }
    let id = row["id"].as_str().unwrap_or_default().to_string();
    api_body(
        handler_registry::delete_repo(
            State(state.clone()),
            identity(owner_id),
            axum::extract::Path(id),
        )
        .await,
    )
    .await?;
    Ok("handler repo archived".into())
}

// ---------- entry actions (confirm/disable/remove/resolve) ----------

pub async fn entry_action(
    state: &AppState,
    owner_id: &str,
    kind: Kind,
    name: &str,
    action: &str,
    new_name: Option<&str>,
) -> Result<Value, String> {
    let lake = state.cfg.lake_dir.clone();
    let mut store = load_store(&lake);
    let now = now_rfc3339();
    let note: String;
    match action {
        "confirm" => {
            let idx = store
                .entries
                .iter()
                .position(|e| e.kind == kind && e.name == name && e.status == "pending_review")
                .ok_or_else(|| format!("no pending_review {} entry {name:?}", kind.as_str()))?;
            let entry = store.entries[idx].clone();
            note = activate_delegate(state, owner_id, &entry).await?;
            store.entries[idx].status = "active".into();
            store.entries[idx].delegate_note = Some(note.clone());
            store.entries[idx].updated_at = now;
        }
        "disable" => {
            let idx = store
                .entries
                .iter()
                .position(|e| {
                    e.kind == kind
                        && e.name == name
                        && matches!(e.status.as_str(), "active" | "pending_review")
                })
                .ok_or_else(|| format!("no active/pending {} entry {name:?}", kind.as_str()))?;
            store.entries[idx].status = "disabled".into();
            store.entries[idx].updated_at = now;
            let entry = store.entries[idx].clone();
            save_store(&lake, &store)?;
            note = deactivate_delegate(state, owner_id, &store, &entry)
                .await
                .unwrap_or_else(|e| format!("delegate disable failed: {e}"));
            let mut store = load_store(&lake);
            if let Some(e) = store
                .entries
                .iter_mut()
                .find(|e| e.kind == kind && e.name == name && e.status == "disabled")
            {
                e.delegate_note = Some(note.clone());
            }
            save_store(&lake, &store)?;
            return Ok(json!({"ok": true, "action": action, "kind": kind,
                             "name": name, "note": note,
                             "entries": store.entries.iter().map(entry_summary).collect::<Vec<_>>()}));
        }
        "remove" => {
            let before = store.entries.len();
            let removed: Vec<Entry> = store
                .entries
                .iter()
                .filter(|e| e.kind == kind && e.name == name)
                .cloned()
                .collect();
            if removed.is_empty() {
                return Err(format!("no {} entry {name:?}", kind.as_str()));
            }
            store
                .entries
                .retain(|e| !(e.kind == kind && e.name == name));
            save_store(&lake, &store)?;
            for entry in &removed {
                if entry.kind == Kind::Mcp {
                    let _ = mcp_apps::remove_distribution_app(state, &entry.name);
                } else if entry.status == "active" {
                    let _ = deactivate_delegate(state, owner_id, &store, entry).await;
                }
            }
            note = format!("removed {} entr{}", before - store.entries.len(), "y");
        }
        "keep" => {
            // Resolve conflict by discarding the parked entry.
            let before = store.entries.len();
            store
                .entries
                .retain(|e| !(e.kind == kind && e.name == name && e.status == "conflict"));
            if store.entries.len() == before {
                return Err(format!("no conflict {} entry {name:?}", kind.as_str()));
            }
            note = "kept existing; conflict discarded".into();
        }
        "replace" => {
            let cidx = store
                .entries
                .iter()
                .position(|e| e.kind == kind && e.name == name && e.status == "conflict")
                .ok_or_else(|| format!("no conflict {} entry {name:?}", kind.as_str()))?;
            let mut entry = store.entries[cidx].clone();
            // Explicit resolution is the confirmation: activate
            // the replacement, then drop the superseded entries.
            note = activate_delegate(state, owner_id, &entry).await?;
            entry.status = "active".into();
            entry.delegate_note = Some(note.clone());
            entry.updated_at = now;
            let superseded: Vec<Entry> = store
                .entries
                .iter()
                .filter(|e| e.kind == kind && e.name == name && e.status != "conflict")
                .cloned()
                .collect();
            store
                .entries
                .retain(|e| !(e.kind == kind && e.name == name));
            store.entries.push(entry);
            save_store(&lake, &store)?;
            for old in &superseded {
                if old.kind == Kind::Mcp
                    && old.source_url
                        != store
                            .entries
                            .last()
                            .map(|e| e.source_url.as_str())
                            .unwrap_or("")
                {
                    // Same MCP id now points at the replacement;
                    // upsert already overwrote the registry row.
                } else if old.status == "active" && old.kind == Kind::Handler {
                    let _ = deactivate_delegate(state, owner_id, &store, old).await;
                }
            }
            return Ok(json!({"ok": true, "action": action, "kind": kind,
                             "name": name, "note": note,
                             "entries": store.entries.iter().map(entry_summary).collect::<Vec<_>>()}));
        }
        "rename" => {
            let new_name = new_name
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .ok_or("rename requires new_name")?;
            if store
                .entries
                .iter()
                .any(|e| e.kind == kind && e.name == new_name && e.status != "removed")
            {
                return Err(format!(
                    "{} entry {new_name:?} already exists",
                    kind.as_str()
                ));
            }
            let idx = store
                .entries
                .iter()
                .position(|e| e.kind == kind && e.name == name && e.status == "conflict")
                .ok_or_else(|| format!("no conflict {} entry {name:?}", kind.as_str()))?;
            store.entries[idx].name = new_name.to_string();
            if kind == Kind::Mcp {
                store.entries[idx].detail["id"] = json!(new_name);
            }
            store.entries[idx].status = "pending_review".into();
            store.entries[idx].updated_at = now;
            let entry = store.entries[idx].clone();
            let _ = park_delegate(state, &entry).await;
            note = format!("renamed conflict to {new_name:?}; pending_review");
        }
        other => {
            return Err(format!(
                "unknown action {other:?} (confirm|disable|remove|keep|replace|rename)"
            ))
        }
    }
    save_store(&lake, &store)?;
    Ok(
        json!({"ok": true, "action": action, "kind": kind, "name": name,
              "note": note,
              "entries": store.entries.iter().map(entry_summary).collect::<Vec<_>>()}),
    )
}

/// Re-run recorded sources (optionally filtered to one kind, or
/// the source of one entry). Preview when `dry_run`.
pub async fn sync_sources(
    state: &AppState,
    owner_id: &str,
    kind: Option<Kind>,
    name: Option<&str>,
    confirm: bool,
    dry_run: bool,
) -> Result<Value, String> {
    let store = load_store(&state.cfg.lake_dir);
    let mut specs: Vec<SourceSpec> = store
        .sources
        .iter()
        .filter(|r| {
            kind.is_none_or(|k| {
                r.kind == k
                    // Handler-pack companions sync via their
                    // handler source record.
                    || (r.kind == Kind::Handler
                        && matches!(k, Kind::Workflow | Kind::Preset | Kind::Mcp))
            })
        })
        .filter(|r| {
            name.is_none_or(|n| {
                store
                    .entries
                    .iter()
                    .any(|e| e.name == n && e.source_url == r.url)
            })
        })
        .map(|r| SourceSpec {
            kind: r.kind,
            url: r.url.clone(),
            ref_: r.ref_.clone(),
            path: r.path.clone(),
            trust: r.trust.clone(),
            name: None,
            optional: false,
        })
        .collect();
    specs.dedup_by(|a, b| {
        a.kind == b.kind && a.url == b.url && a.ref_ == b.ref_ && a.path == b.path
    });
    if specs.is_empty() {
        return Err("no recorded distribution sources match; run setup/add first".into());
    }
    let plan = plan_setup(state, &specs).await?;
    if dry_run {
        Ok(plan_json(&plan, false))
    } else {
        apply_plan(state, owner_id, &specs, &plan, confirm).await
    }
}

pub fn registry_json(state: &AppState) -> Value {
    let store = load_store(&state.cfg.lake_dir);
    json!({
        "version": store.version,
        "sources": store.sources.iter().map(|s| json!({
            "kind": s.kind, "url": s.url, "ref": s.ref_, "path": s.path,
            "trust": s.trust, "commit": s.commit,
            "last_sync_at": s.last_sync_at, "last_error": s.last_error,
        })).collect::<Vec<_>>(),
        "entries": store.entries.iter().map(entry_summary).collect::<Vec<_>>(),
    })
}

// ---------- HTTP API ----------

fn owner_of(
    identity: &Option<Extension<AuthIdentity>>,
) -> Result<String, (StatusCode, Json<Value>)> {
    identity
        .as_ref()
        .map(|Extension(id)| id.key_id.clone())
        .filter(|k| !k.is_empty())
        .ok_or_else(|| {
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": "authenticated identity required"})),
            )
        })
}
fn api_err(msg: String) -> (StatusCode, Json<Value>) {
    (StatusCode::BAD_REQUEST, Json(json!({"error": msg})))
}

/// Accept `{config_text}`, `{config: {...}}`, `{sources: [...]}`,
/// shorthand lists, or a single `{kind, url, ref?, path?, trust?}`.
fn specs_from_body(body: &Value) -> Result<Vec<SourceSpec>, String> {
    if let Some(text) = body["config_text"].as_str() {
        return parse_setup_config(text);
    }
    if let Some(cfg) = body.get("config") {
        if let Some(text) = cfg.as_str() {
            return parse_setup_config(text);
        }
        return normalize_config(cfg);
    }
    if body.get("sources").is_some()
        || ["skills", "handlers", "mcp", "workflows", "presets"]
            .iter()
            .any(|k| body.get(k).is_some())
    {
        return normalize_config(body);
    }
    if body.get("url").is_some() {
        let spec = spec_from_value(body, None)?;
        spec.validate()?;
        return Ok(vec![spec]);
    }
    Err("expected config_text, config, sources, or {kind, url}".into())
}

pub async fn get_registry(State(state): State<AppState>) -> Json<Value> {
    Json(registry_json(&state))
}

pub async fn preview(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let specs = specs_from_body(&body).map_err(api_err)?;
    let plan = plan_setup(&state, &specs).await.map_err(api_err)?;
    Ok(Json(plan_json(&plan, false)))
}

pub async fn apply(
    State(state): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let owner_id = owner_of(&identity)?;
    let specs = specs_from_body(&body).map_err(api_err)?;
    let confirm = body["confirm"].as_bool().unwrap_or(false);
    let plan = plan_setup(&state, &specs).await.map_err(api_err)?;
    let out = apply_plan(&state, &owner_id, &specs, &plan, confirm)
        .await
        .map_err(api_err)?;
    Ok(Json(out))
}

pub async fn entry_action_api(
    State(state): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let owner_id = owner_of(&identity)?;
    let kind = Kind::parse(body["kind"].as_str().unwrap_or("")).map_err(api_err)?;
    let name = body["name"].as_str().unwrap_or("");
    let action = body["action"].as_str().unwrap_or("");
    if name.is_empty() || action.is_empty() {
        return Err(api_err("kind, name and action are required".into()));
    }
    let out = entry_action(
        &state,
        &owner_id,
        kind,
        name,
        action,
        body["new_name"].as_str(),
    )
    .await
    .map_err(api_err)?;
    Ok(Json(out))
}

pub async fn sync_api(
    State(state): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let owner_id = owner_of(&identity)?;
    let kind = match body["kind"].as_str() {
        Some(k) if !k.is_empty() => Some(Kind::parse(k).map_err(api_err)?),
        _ => None,
    };
    let out = sync_sources(
        &state,
        &owner_id,
        kind,
        body["name"].as_str().filter(|s| !s.is_empty()),
        body["confirm"].as_bool().unwrap_or(false),
        body["dry_run"].as_bool().unwrap_or(false),
    )
    .await
    .map_err(api_err)?;
    Ok(Json(out))
}

// ---------- CLI (`raxor setup`, `raxor registry …`) ----------

pub const CLI_HELP: &str = "\
raxor setup [--config FILE | FILE] [--skills URL]... [--handlers URL]...
            [--mcp URL]... [--workflows URL]... [--presets URL]...
            [--ref REF] [--path SUBDIR]
            [--trust review|trusted] [--dry-run] [--confirm] [--json]
  Register skills/handlers/MCP apps/workflows/presets from git
  repos. URL may be a remote git URL, a local path
  (/path/to/repo), or file:///path/to/repo (no network for
  local repos). --handlers also discovers the pack's workflows/,
  presets/, and app/ (MCP) alongside handlers/.
  Without --config/flags, ./raxor.yaml|raxor.yml|raxor.json is used.
  Default: apply, parking entries pending_review. --dry-run only
  previews (new/changed/conflict/unchanged/removed). --confirm
  also activates non-conflicting entries. Conflicts never
  auto-resolve. Also spelled `raxor --setup …`.

raxor registry list [--kind KIND] [--json]
raxor registry add <kind> <url> [--ref REF] [--path SUBDIR]
                   [--trust review|trusted] [--confirm] [--json]
raxor registry sync [kind] [name] [--dry-run] [--confirm] [--json]
raxor registry confirm|disable|remove <kind> <name>
raxor registry resolve <kind> <name> keep|replace|rename [new_name]

kind: skill | handler | mcp | workflow | preset
Run setup/registry while the server is stopped (one instance per
lake dir), or use the Distribution card in the UI while it runs.";

/// AppState without startup reconciliation: CLI setup must not
/// mark a running server's runs orphaned or adopt its children.
async fn cli_state(cfg: Config) -> anyhow::Result<AppState> {
    let mut cfg = cfg;
    std::fs::create_dir_all(&cfg.lake_dir)?;
    cfg.lake_dir = Config::absolutize(&cfg.lake_dir);
    let pool = crate::db::connect(&cfg).await?;
    crate::db::migrate(&pool, &cfg).await?;
    Ok(AppState {
        pool,
        cfg: std::sync::Arc::new(cfg),
        acp: crate::bridge::AcpRegistry::default(),
        frontend_mcp: crate::frontend_mcp::FrontendMcpState::default(),
        git_status_cache: std::sync::Arc::new(std::sync::Mutex::new(Default::default())),
        workflow_workers: std::sync::Arc::new(std::sync::Mutex::new(Default::default())),
        workflow_live_claims: std::sync::Arc::new(std::sync::Mutex::new(Default::default())),
        acp_executor: crate::acp_executor::AcpTaskExecutor::new(),
        resource_monitor: std::sync::Arc::new(crate::telemetry::OsResourceMonitor::new()),
        services: crate::services::new_registry(),
        llm_steer: std::sync::Arc::new(std::sync::Mutex::new(Default::default())),
    })
}

struct Flags {
    positional: Vec<String>,
    values: Vec<(String, String)>,
    switches: Vec<String>,
}
impl Flags {
    fn parse(args: &[String], value_flags: &[&str]) -> Result<Self, String> {
        let mut out = Flags {
            positional: vec![],
            values: vec![],
            switches: vec![],
        };
        let mut i = 0;
        while i < args.len() {
            let a = &args[i];
            if let Some((k, v)) = a.split_once('=') {
                if k.starts_with("--") {
                    out.values.push((k.to_string(), v.to_string()));
                    i += 1;
                    continue;
                }
            }
            if value_flags.contains(&a.as_str()) {
                let v = args
                    .get(i + 1)
                    .ok_or_else(|| format!("{a} requires a value"))?;
                out.values.push((a.clone(), v.clone()));
                i += 2;
            } else if a.starts_with("--") {
                out.switches.push(a.clone());
                i += 1;
            } else {
                out.positional.push(a.clone());
                i += 1;
            }
        }
        Ok(out)
    }
    fn all(&self, name: &str) -> Vec<String> {
        self.values
            .iter()
            .filter(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
            .collect()
    }
    fn one(&self, name: &str) -> Option<String> {
        self.all(name).into_iter().last()
    }
    fn has(&self, name: &str) -> bool {
        self.switches.iter().any(|s| s == name)
    }
}

fn print_plan(value: &Value) {
    let counts = &value["counts"];
    println!(
        "plan: {} new, {} changed, {} conflict, {} unchanged, {} removed{}",
        counts["new"].as_u64().unwrap_or(0),
        counts["changed"].as_u64().unwrap_or(0),
        counts["conflict"].as_u64().unwrap_or(0),
        counts["unchanged"].as_u64().unwrap_or(0),
        counts["removed"].as_u64().unwrap_or(0),
        if value["applied"].as_bool().unwrap_or(false) {
            " (applied)"
        } else {
            " (dry-run, nothing applied)"
        }
    );
    if let Some(items) = value["items"].as_array() {
        for item in items {
            println!(
                "  {:9} {:8} {}  {} @ {}",
                item["action"].as_str().unwrap_or(""),
                item["kind"].as_str().unwrap_or(""),
                item["name"].as_str().unwrap_or(""),
                item["source_url"].as_str().unwrap_or(""),
                short(item["commit"].as_str().unwrap_or(""))
            );
            if item["action"].as_str() == Some("conflict") {
                println!(
                    "            conflicts with existing {} @ {} — resolve: \
                     raxor registry resolve {} {} keep|replace|rename [new_name]",
                    item["existing"]["source_url"].as_str().unwrap_or(""),
                    short(item["existing"]["commit"].as_str().unwrap_or("")),
                    item["kind"].as_str().unwrap_or(""),
                    item["name"].as_str().unwrap_or("")
                );
            }
        }
    }
    if let Some(results) = value["results"].as_array() {
        for r in results {
            if let Some(note) = r["note"].as_str().filter(|n| !n.is_empty()) {
                println!("  note: {note}");
            }
        }
    }
}

fn print_registry(value: &Value, kind: Option<Kind>) {
    if let Some(sources) = value["sources"].as_array() {
        for s in sources {
            if kind.is_some_and(|k| s["kind"].as_str() != Some(k.as_str())) {
                continue;
            }
            println!(
                "source {:8} {} @ {} (trust {})",
                s["kind"].as_str().unwrap_or(""),
                s["url"].as_str().unwrap_or(""),
                short(s["commit"].as_str().unwrap_or("-")),
                s["trust"].as_str().unwrap_or("review")
            );
        }
    }
    if let Some(entries) = value["entries"].as_array() {
        for e in entries {
            if kind.is_some_and(|k| e["kind"].as_str() != Some(k.as_str())) {
                continue;
            }
            println!(
                "{:14} {:8} {}  {} @ {} #{}",
                e["status"].as_str().unwrap_or(""),
                e["kind"].as_str().unwrap_or(""),
                e["name"].as_str().unwrap_or(""),
                e["source_url"].as_str().unwrap_or(""),
                short(e["commit"].as_str().unwrap_or("")),
                short(e["content_hash"].as_str().unwrap_or(""))
            );
        }
    }
}

/// `args` excludes argv[0]; first element is `setup`/`--setup` or
/// `registry`. Returns process exit code.
pub async fn run_cli(args: &[String], cfg: Config) -> anyhow::Result<i32> {
    let (cmd, rest) = args
        .split_first()
        .ok_or_else(|| anyhow::anyhow!(CLI_HELP))?;
    let state = cli_state(cfg).await?;
    // Local CLI acts as the bootstrap owner (same identity the
    // first-run API key carries), so handler repos it creates are
    // visible to the UI connected with that key.
    let owner_id = "bootstrap";
    match cmd.as_str() {
        "setup" | "--setup" => {
            let flags = Flags::parse(
                rest,
                &[
                    "--config",
                    "--skills",
                    "--handlers",
                    "--mcp",
                    "--workflows",
                    "--presets",
                    "--ref",
                    "--path",
                    "--trust",
                ],
            )
            .map_err(anyhow::Error::msg)?;
            let mut specs: Vec<SourceSpec> = Vec::new();
            let config_path = flags
                .one("--config")
                .or_else(|| flags.positional.first().cloned());
            if let Some(path) = &config_path {
                let text = std::fs::read_to_string(path)
                    .map_err(|e| anyhow::anyhow!("cannot read config {path}: {e}"))?;
                specs.extend(parse_setup_config(&text).map_err(anyhow::Error::msg)?);
            }
            for (flag, kind) in [
                ("--skills", Kind::Skill),
                ("--handlers", Kind::Handler),
                ("--mcp", Kind::Mcp),
                ("--workflows", Kind::Workflow),
                ("--presets", Kind::Preset),
            ] {
                for url in flags.all(flag) {
                    specs.push(SourceSpec {
                        kind,
                        url,
                        ref_: flags.one("--ref"),
                        path: flags.one("--path"),
                        trust: flags.one("--trust").unwrap_or_else(default_trust),
                        name: None,
                        optional: false,
                    });
                }
            }
            if specs.is_empty() {
                for candidate in ["raxor.yaml", "raxor.yml", "raxor.json"] {
                    if Path::new(candidate).is_file() {
                        let text = std::fs::read_to_string(candidate)?;
                        specs = parse_setup_config(&text).map_err(anyhow::Error::msg)?;
                        break;
                    }
                }
            }
            if specs.is_empty() {
                anyhow::bail!(
                    "no sources: pass --config FILE, --skills/--handlers/--mcp/--workflows/--presets URL-or-local-path, \
                     or create ./raxor.yaml\n\n{CLI_HELP}"
                );
            }
            let plan = plan_setup(&state, &specs)
                .await
                .map_err(anyhow::Error::msg)?;
            let out = if flags.has("--dry-run") {
                plan_json(&plan, false)
            } else {
                apply_plan(&state, owner_id, &specs, &plan, flags.has("--confirm"))
                    .await
                    .map_err(anyhow::Error::msg)?
            };
            if flags.has("--json") {
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else {
                print_plan(&out);
                if !flags.has("--dry-run") && !flags.has("--confirm") {
                    println!(
                        "entries park as pending_review; confirm with \
                         `raxor registry confirm <kind> <name>` or re-run with --confirm"
                    );
                }
            }
            Ok(0)
        }
        "registry" => {
            let (sub, rest) = rest
                .split_first()
                .ok_or_else(|| anyhow::anyhow!(CLI_HELP))?;
            let flags = Flags::parse(rest, &["--kind", "--ref", "--path", "--trust"])
                .map_err(anyhow::Error::msg)?;
            let json_out = flags.has("--json");
            let emit = |v: &Value| {
                if json_out {
                    println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
                }
            };
            match sub.as_str() {
                "list" => {
                    let kind = flags
                        .one("--kind")
                        .map(|k| Kind::parse(&k))
                        .transpose()
                        .map_err(anyhow::Error::msg)?;
                    let value = registry_json(&state);
                    if json_out {
                        emit(&value);
                    } else {
                        print_registry(&value, kind);
                    }
                    Ok(0)
                }
                "add" => {
                    let (kind_s, url) = match flags.positional.as_slice() {
                        [k, u, ..] => (k.clone(), u.clone()),
                        _ => anyhow::bail!("usage: raxor registry add <kind> <url>"),
                    };
                    let spec = SourceSpec {
                        kind: Kind::parse(&kind_s).map_err(anyhow::Error::msg)?,
                        url,
                        ref_: flags.one("--ref"),
                        path: flags.one("--path"),
                        trust: flags.one("--trust").unwrap_or_else(default_trust),
                        name: None,
                        optional: false,
                    };
                    let specs = vec![spec];
                    let plan = plan_setup(&state, &specs)
                        .await
                        .map_err(anyhow::Error::msg)?;
                    let out = apply_plan(&state, owner_id, &specs, &plan, flags.has("--confirm"))
                        .await
                        .map_err(anyhow::Error::msg)?;
                    if json_out {
                        emit(&out);
                    } else {
                        print_plan(&out);
                    }
                    Ok(0)
                }
                "sync" => {
                    let kind = flags
                        .positional
                        .first()
                        .map(|k| Kind::parse(k))
                        .transpose()
                        .map_err(anyhow::Error::msg)?;
                    let out = sync_sources(
                        &state,
                        owner_id,
                        kind,
                        flags.positional.get(1).map(String::as_str),
                        flags.has("--confirm"),
                        flags.has("--dry-run"),
                    )
                    .await
                    .map_err(anyhow::Error::msg)?;
                    if json_out {
                        emit(&out);
                    } else {
                        print_plan(&out);
                    }
                    Ok(0)
                }
                "confirm" | "disable" | "remove" => {
                    let (kind_s, name) = match flags.positional.as_slice() {
                        [k, n, ..] => (k.clone(), n.clone()),
                        _ => anyhow::bail!("usage: raxor registry {sub} <kind> <name>"),
                    };
                    let out = entry_action(
                        &state,
                        owner_id,
                        Kind::parse(&kind_s).map_err(anyhow::Error::msg)?,
                        &name,
                        sub,
                        None,
                    )
                    .await
                    .map_err(anyhow::Error::msg)?;
                    if json_out {
                        emit(&out);
                    } else {
                        println!(
                            "{} {} {}: {}",
                            sub,
                            kind_s,
                            name,
                            out["note"].as_str().unwrap_or("ok")
                        );
                    }
                    Ok(0)
                }
                "resolve" => {
                    let (kind_s, name, action, new_name) = match flags.positional.as_slice() {
                        [k, n, a, rest @ ..] => (
                            k.clone(),
                            n.clone(),
                            a.clone(),
                            rest.first().cloned(),
                        ),
                        _ => anyhow::bail!(
                            "usage: raxor registry resolve <kind> <name> keep|replace|rename [new_name]"
                        ),
                    };
                    if !matches!(action.as_str(), "keep" | "replace" | "rename") {
                        anyhow::bail!("resolve action must be keep|replace|rename");
                    }
                    let out = entry_action(
                        &state,
                        owner_id,
                        Kind::parse(&kind_s).map_err(anyhow::Error::msg)?,
                        &name,
                        &action,
                        new_name.as_deref(),
                    )
                    .await
                    .map_err(anyhow::Error::msg)?;
                    if json_out {
                        emit(&out);
                    } else {
                        println!(
                            "resolve {} {} {}: {}",
                            kind_s,
                            name,
                            action,
                            out["note"].as_str().unwrap_or("ok")
                        );
                    }
                    Ok(0)
                }
                other => anyhow::bail!("unknown registry subcommand {other:?}\n\n{CLI_HELP}"),
            }
        }
        other => anyhow::bail!("unknown command {other:?}\n\n{CLI_HELP}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yaml_and_json_config_parse() {
        let yaml = "\
version: 1
sources:
  - kind: skill
    url: https://github.com/example/skills.git
    ref: main
    trust: trusted
  - kind: mcp
    url: /tmp/apps # local
    path: sub/dir
skills:
  - https://github.com/example/more-skills.git
workflows:
  - url: https://github.com/example/flows.git
";
        let specs = parse_setup_config(yaml).unwrap();
        assert_eq!(specs.len(), 4);
        assert_eq!(specs[0].kind, Kind::Skill);
        assert!(specs[0].trusted());
        assert_eq!(specs[1].path.as_deref(), Some("sub/dir"));
        assert_eq!(specs[2].kind, Kind::Skill);
        assert_eq!(specs[3].kind, Kind::Workflow);

        let json = r#"{"sources":[{"kind":"handlers","url":"https://x/y.git"}]}"#;
        let specs = parse_setup_config(json).unwrap();
        assert_eq!(specs[0].kind, Kind::Handler);

        assert!(parse_setup_config("sources:\n  - kind: nope\n    url: x").is_err());
        assert!(parse_setup_config("version: 1").is_err());
        assert!(parse_setup_config("").is_err());
    }

    #[test]
    fn yaml_list_at_key_indent_and_quoted_url() {
        let yaml = "skills:\n- \"https://github.com/example/skills.git\"\n";
        let specs = parse_setup_config(yaml).unwrap();
        assert_eq!(specs[0].url, "https://github.com/example/skills.git");
    }
}
