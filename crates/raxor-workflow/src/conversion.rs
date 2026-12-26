//! Conversation -> workflow conversion (WORKFLOW-ADR §6.2, §8.1,
//! §15.13). Pure compiler: the server resolves an explicit source
//! scope (prompt unit / branch / selected messages+parts) from
//! persisted `messages`/`parts_json` rows into a [`ResolvedSource`];
//! this module deterministically compiles it into a proposed
//! template definition plus per-transition provenance and
//! side-effect classification, and validates untrusted LLM drafts
//! against the same scope. A proposal is never executable: only an
//! explicitly published immutable revision can run (server-enforced).
//!
//! Compilation rules (deterministic, no LLM):
//! - the first user prompt becomes the `prompt` parameter (default =
//!   source text, editable at run time); later user prompts become
//!   `prompt_N` parameters plus an agent transition;
//! - each persisted tool-call part becomes one `raxor.agent_task`
//!   transition (there is no registered tool adapter that could
//!   replay it deterministically, and a displayed tool call is never
//!   assumed safe to repeat — §6.2), carrying provenance refs to the
//!   exact message/part/tool-call ids;
//! - reasoning and intermediate text parts are provenance
//!   annotations on the following transition, never fabricated
//!   executable steps;
//! - the final assistant text becomes a `builtin.map` transition
//!   recording the source final-answer excerpt as an example output;
//! - with no tool calls, one agent transition executes the prompt
//!   parameter under an explicit bounded context policy.
//!
//! Every transition gets a side-effect classification
//! (`pure` / `local_idempotent` / `external_non_idempotent`) shown
//! before publish, with a retry/idempotency policy or an explicit
//! `requires_user_review` flag. A classification is
//! `max(source-tool effect, registered handler effect)` — never a
//! downgrade of the handler that will run — so tool transitions
//! compiled to `raxor.agent_task` are always
//! `external_non_idempotent`, max 1 attempt, no blind retry, even
//! when the source tool looked read-only (that signal is kept as
//! an annotation). Unknown tools additionally require review.
//! Shell/python/node scripts recovered from tool calls are carried
//! as `script_draft` annotations for the handler-registry draft
//! flow (see [`ScriptDraft`]); labels stay short and script-free.
use crate::template::*;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

pub const CONVERSION_SCHEMA: &str = "raxor.workflow-conversion.v1";
/// Compiler cap, below the template transition bound, leaving room
/// for the final-answer transition.
pub const MAX_SOURCE_TRANSITIONS: usize = 100;
const MAX_PROMPT_CHARS: usize = 8192;
const MAX_INSTRUCTION_ARGS_CHARS: usize = 3000;
const MAX_FINAL_EXCERPT_CHARS: usize = 2000;

/// One persisted message in the resolved source scope. `parts` holds
/// only the selected parts (all parts for prompt-unit/branch scopes),
/// each tagged with its original index via [`SourcePart`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceMessage {
    pub id: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub sequence: i64,
    /// Plain text (content_json.text / text parts), may be empty.
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub parts: Vec<SourcePart>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourcePart {
    /// Index into the persisted `parts_json` array.
    pub index: usize,
    pub part: Value,
}

/// The explicit, server-resolved conversion input. Excluded
/// branches/messages are absent here by construction (§6.2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedSource {
    pub conversation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_id: Option<String>,
    /// "prompt_unit" | "branch" | "selected"
    pub scope_kind: String,
    pub messages: Vec<SourceMessage>,
}

impl ResolvedSource {
    /// Ordered message ids in scope.
    pub fn message_ids(&self) -> Vec<String> {
        self.messages.iter().map(|m| m.id.clone()).collect()
    }
    /// Ordered part refs in scope: message id + part index + type
    /// (+ tool-call id for tool-call parts).
    pub fn part_refs(&self) -> Vec<Value> {
        let mut refs = Vec::new();
        for m in &self.messages {
            for p in &m.parts {
                refs.push(part_ref(m, p));
            }
        }
        refs
    }
    /// Content hash over the canonical resolved scope (ids, roles,
    /// branch, text, selected parts). Any source edit changes it.
    pub fn content_hash(&self) -> String {
        let v = serde_json::to_value(self).unwrap_or(Value::Null);
        sha256_hex(canonical_json(&v).as_bytes())
    }
    /// Persisted scope record: ids + hash only, never a second copy
    /// of the conversation content.
    pub fn scope_record(&self) -> Value {
        json!({
            "schema_version": CONVERSION_SCHEMA,
            "kind": self.scope_kind,
            "conversation_id": self.conversation_id,
            "branch_id": self.branch_id,
            "message_ids": self.message_ids(),
            "part_refs": self.part_refs(),
            "messages": self.messages.iter().map(|m| json!({
                "id": m.id, "role": m.role, "sequence": m.sequence,
                "branch_id": m.branch_id, "run_id": m.run_id,
            })).collect::<Vec<_>>(),
            "content_hash": self.content_hash(),
        })
    }
}

fn part_ref(m: &SourceMessage, p: &SourcePart) -> Value {
    let mut r = json!({
        "message_id": m.id,
        "part_index": p.index,
        "part_type": p.part["type"].as_str().unwrap_or("unknown"),
    });
    if let Some(tc) = p.part["toolCallId"].as_str() {
        r["tool_call_id"] = json!(tc);
    }
    if let Some(name) = p.part["toolName"].as_str() {
        r["tool_name"] = json!(name);
    }
    r
}

/// Per-transition side-effect classification shown pre-publish.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransitionClassification {
    pub transition_key: String,
    pub handler_key: String,
    pub effect_class: EffectClass,
    /// Retry/idempotency policy; `None` only when
    /// `requires_user_review` is set (policy must then be decided
    /// by the reviewer before publish acknowledgement).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_policy: Option<String>,
    pub max_attempts: u32,
    pub requires_user_review: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub review_reasons: Vec<String>,
    /// Source message/part/tool-call refs motivating this transition.
    #[serde(default)]
    pub source_refs: Vec<Value>,
    /// Reasoning/text/data parts folded in as provenance only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub annotations: Vec<Value>,
}

/// A compiled (or LLM-drafted, validated) proposal body.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompiledProposal {
    pub definition: TemplateDefinition,
    pub classifications: Vec<TransitionClassification>,
    /// Executors (registered handler keys) the definition needs.
    pub executors: Vec<String>,
    /// Permission summary derived from handler effect classes.
    pub permissions: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

fn err(code: &str, path: &str, message: impl Into<String>) -> TemplateError {
    // TemplateError fields are pub; construct directly.
    TemplateError {
        code: code.into(),
        path: path.into(),
        message: message.into(),
    }
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max).collect()
    }
}

const SECRET_KEYS: &[&str] = &[
    "password",
    "secret",
    "api_key",
    "apikey",
    "access_token",
    "credential",
    "private_key",
    "authorization",
    "token",
];

/// Redact secret-shaped values and bound sizes before source tool
/// args are embedded in a template. Returns true if anything was
/// redacted (review flag + warning).
fn sanitize_args(v: &Value, depth: usize, redacted: &mut bool) -> Value {
    if depth > 6 {
        return json!("[truncated]");
    }
    match v {
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, val) in map.iter().take(64) {
                if SECRET_KEYS.contains(&k.to_lowercase().as_str()) && val.is_string() {
                    *redacted = true;
                    out.insert(k.clone(), json!({"secret_ref": "redacted-source-secret"}));
                } else {
                    out.insert(k.clone(), sanitize_args(val, depth + 1, redacted));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .take(64)
                .map(|i| sanitize_args(i, depth + 1, redacted))
                .collect(),
        ),
        Value::String(s) => json!(truncate_chars(s, 2000)),
        other => other.clone(),
    }
}

/// Classify a source tool by name. Read-only-looking tools are
/// `local_idempotent`; mutating or unknown tools are
/// `external_non_idempotent`, unknown ones also review-required:
/// a displayed tool call is never inferred safe to repeat (§6.2).
/// This is only the *tool* signal: a transition's classification is
/// `max(tool effect, registered handler effect)` and must never
/// claim to be safer than the handler that will actually run (a
/// read-looking tool compiled to `raxor.agent_task` is still
/// `external_non_idempotent`, max 1 attempt, no blind retry).
pub fn classify_tool_name(name: &str) -> (EffectClass, bool, Option<String>) {
    let n = name.to_lowercase();
    let seg: Vec<&str> = n
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    let has = |words: &[&str]| seg.iter().any(|s| words.contains(s));
    const READ: &[&str] = &[
        "read", "search", "list", "get", "fetch", "view", "find", "grep", "glob", "cat", "ls",
        "show", "describe", "inspect", "query", "lookup", "stat",
    ];
    const WRITE: &[&str] = &[
        "write", "edit", "delete", "remove", "create", "update", "exec", "shell", "run", "bash",
        "post", "send", "publish", "push", "commit", "move", "rename", "mkdir", "touch", "apply",
        "patch", "insert", "upload", "deploy", "kill", "cancel",
    ];
    if has(WRITE) {
        (
            EffectClass::ExternalNonIdempotent,
            false,
            Some(
                "no blind retry: unknown external effects require reconciliation \
                 before any re-attempt"
                    .into(),
            ),
        )
    } else if has(READ) {
        (
            EffectClass::LocalIdempotent,
            false,
            Some(
                "source tool looked read-only (local_idempotent as a tool); \
                 the executing handler's class still governs retries"
                    .into(),
            ),
        )
    } else {
        (EffectClass::ExternalNonIdempotent, true, None)
    }
}

pub fn effect_class_name(effect: EffectClass) -> &'static str {
    match effect {
        EffectClass::Pure => "pure",
        EffectClass::LocalIdempotent => "local_idempotent",
        EffectClass::ExternalNonIdempotent => "external_non_idempotent",
    }
}

/// The more conservative of two effect classes. Classifications are
/// built with this so they can upgrade but never downgrade the
/// registered handler's class (the invariant `validate_llm_draft`
/// enforces on untrusted drafts — the compiler must satisfy it too,
/// since the UI round-trips its own output back as an `llm_draft`).
pub fn max_effect_class(a: EffectClass, b: EffectClass) -> EffectClass {
    if effect_rank(a) >= effect_rank(b) {
        a
    } else {
        b
    }
}

/// A script recovered from a shell/python/node tool call (heredoc
/// or `-c`/`-e`), carried as a `script_draft` classification
/// annotation so it can be turned into a real script handler via
/// the handler-registry draft flow. It is deliberately NOT wired
/// to a pinned handler here: registry drafts are uncommitted
/// worktree branches with no pin/current registration (the user
/// reviews, commits, and syncs them), and a recovered script does
/// not yet speak the handler stdin-envelope/JSON-stdout contract,
/// so auto-registering it during proposal compilation would both
/// side-effect git on every propose/revise and pin something that
/// cannot run as-is. Until then the transition stays an agent task.
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptDraft {
    /// `python` | `bash` | `typescript` (the registry's
    /// `ScriptLanguage` names; node sources map to `typescript`,
    /// which is what the registry runs under node).
    pub language: &'static str,
    /// Interpreter as invoked in the source (`python3`, `bash`,
    /// `node`, ...), for labels.
    pub interpreter: String,
    pub source: String,
    /// True when the recovered source may be incomplete (no
    /// closing heredoc delimiter / size cap hit).
    pub truncated: bool,
}

const MAX_SCRIPT_DRAFT_CHARS: usize = 8000;
/// Transition labels are diagram box text: first line only, capped.
const MAX_LABEL_CHARS: usize = 48;

fn interpreter_language(token: &str) -> Option<(&'static str, String)> {
    let base = token.rsplit('/').next().unwrap_or(token);
    let base = base.trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | ';' | '('));
    let language = if base == "python" || base.starts_with("python3") || base.starts_with("python2")
    {
        "python"
    } else if matches!(base, "bash" | "sh" | "zsh" | "dash") {
        "bash"
    } else if matches!(base, "node" | "tsx" | "ts-node" | "deno" | "bun") {
        "typescript"
    } else {
        return None;
    };
    Some((language, base.to_string()))
}

/// Interpreter heading a command in a prefix, skipping env
/// assignments and `sudo`/`env` wrappers. Compound commands
/// (`cd x && python3 - <<'PY'`) check each `&&`/`;`/`|` segment's
/// head token, last segment first (the heredoc/inline payload
/// attaches to the final command); a mere mention of an
/// interpreter as another command's argument does not count.
fn command_interpreter(prefix: &str) -> Option<(&'static str, String)> {
    let segments: Vec<&str> = prefix
        .split([';', '|', '&'])
        .collect();
    for segment in segments.iter().rev() {
        for token in segment.split_whitespace() {
            if token.contains('=') && !token.starts_with('-') {
                continue; // VAR=value assignment
            }
            if matches!(token, "sudo" | "env" | "command" | "time") {
                continue;
            }
            if let Some(found) = interpreter_language(token) {
                return Some(found);
            }
            break; // head token is some other command
        }
    }
    None
}

fn heredoc_script(text: &str) -> Option<ScriptDraft> {
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let Some(at) = line.find("<<") else { continue };
        // `<<<` herestring is not a heredoc body.
        if line[at..].starts_with("<<<") {
            continue;
        }
        let Some((language, interpreter)) = command_interpreter(&line[..at]) else {
            continue;
        };
        let rest = line[at + 2..].trim_start_matches('-').trim_start();
        let rest = rest.strip_prefix(['\'', '"']).unwrap_or(rest);
        let delim: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if delim.is_empty() {
            continue;
        }
        let mut body: Vec<&str> = Vec::new();
        let mut closed = false;
        for next in lines.by_ref() {
            if next.trim() == delim {
                closed = true;
                break;
            }
            body.push(next);
        }
        let source = body.join("\n");
        if source.trim().is_empty() {
            continue;
        }
        let truncated = !closed || source.chars().count() > MAX_SCRIPT_DRAFT_CHARS;
        return Some(ScriptDraft {
            language,
            interpreter,
            source: truncate_chars(&source, MAX_SCRIPT_DRAFT_CHARS),
            truncated,
        });
    }
    None
}

/// `python3 -c '...'`, `bash -c "..."`, `node -e '...'` (also
/// `--eval`). The quoted payload is the script source.
fn inline_script(text: &str) -> Option<ScriptDraft> {
    let first_line = text.lines().next().unwrap_or("");
    let (language, interpreter) = command_interpreter(first_line)?;
    let flag = match language {
        "typescript" => ["-e", "--eval"].as_slice(),
        "bash" => ["-c", "-lc"].as_slice(),
        _ => ["-c"].as_slice(),
    };
    // Find the flag as a standalone token before the first quote
    // (so a `-c` inside some other argument's payload does not
    // count), then take the quoted remainder of the whole text
    // (payloads may span lines).
    let search_limit = text.find(['\'', '"']).unwrap_or(text.len());
    let mut search_from = 0usize;
    loop {
        if search_from >= search_limit {
            return None;
        }
        let rest = &text[search_from..search_limit];
        let mut found: Option<(usize, usize)> = None; // (flag end, _)
        for f in flag {
            if let Some(at) = rest.find(f) {
                let before_ok = at == 0 || rest[..at].ends_with(|c: char| c.is_whitespace());
                let after = &rest[at + f.len()..];
                let after_ok = after.starts_with(|c: char| c.is_whitespace());
                if before_ok && after_ok {
                    let end = search_from + at + f.len();
                    if found.is_none_or(|(e, _)| end < e) {
                        found = Some((end, 0));
                    }
                }
            }
        }
        let (flag_end, _) = found?;
        let payload = text[flag_end..].trim_start();
        let mut chars = payload.chars();
        let quote = chars.next()?;
        if quote != '\'' && quote != '"' {
            search_from = flag_end;
            continue;
        }
        let inner = &payload[quote.len_utf8()..];
        // Closing quote: for double quotes honour backslash escapes;
        // single-quoted shell payloads have no escapes.
        let mut end = None;
        let mut escaped = false;
        for (i, c) in inner.char_indices() {
            if escaped {
                escaped = false;
            } else if c == '\\' && quote == '"' {
                escaped = true;
            } else if c == quote {
                end = Some(i);
                break;
            }
        }
        let (raw, closed) = match end {
            Some(i) => (&inner[..i], true),
            None => (inner, false),
        };
        let source = if quote == '"' {
            raw.replace("\\\"", "\"")
                .replace("\\$", "$")
                .replace("\\\\", "\\")
        } else {
            raw.to_string()
        };
        if source.trim().is_empty() {
            return None;
        }
        let truncated = !closed || source.chars().count() > MAX_SCRIPT_DRAFT_CHARS;
        return Some(ScriptDraft {
            language,
            interpreter,
            source: truncate_chars(&source, MAX_SCRIPT_DRAFT_CHARS),
            truncated,
        });
    }
}

fn collect_arg_strings(v: &Value, depth: usize, out: &mut Vec<String>) {
    if depth > 4 || out.len() >= 32 {
        return;
    }
    match v {
        Value::String(s) => out.push(s.clone()),
        Value::Array(items) => {
            for i in items {
                collect_arg_strings(i, depth + 1, out);
            }
        }
        Value::Object(map) => {
            // Command-shaped keys first: they are where scripts live.
            for key in ["command", "cmd", "script", "code", "input"] {
                if let Some(val) = map.get(key) {
                    collect_arg_strings(val, depth + 1, out);
                }
            }
            for (k, val) in map {
                if !matches!(k.as_str(), "command" | "cmd" | "script" | "code" | "input") {
                    collect_arg_strings(val, depth + 1, out);
                }
            }
        }
        _ => {}
    }
}

/// Detect a shell/python/node script inside a tool call. The tool
/// name itself is a candidate: some agents surface the whole
/// command (heredoc included) as the tool title. `args` should be
/// the sanitized args so secret-shaped values stay redacted.
pub fn detect_script_draft(tool_name: &str, args: &Value) -> Option<ScriptDraft> {
    let mut candidates = vec![tool_name.to_string()];
    collect_arg_strings(args, 0, &mut candidates);
    for cand in &candidates {
        if let Some(draft) = heredoc_script(cand) {
            return Some(draft);
        }
    }
    for cand in &candidates {
        if let Some(draft) = inline_script(cand) {
            return Some(draft);
        }
    }
    None
}

/// Short diagram label for a tool transition: `Tool: python3
/// script` for a recovered script, else the tool name's first line
/// collapsed and capped at [`MAX_LABEL_CHARS`]. Script/command
/// text never lands in the label; it stays in the transition's
/// instruction args and the classification provenance.
pub fn short_tool_label(tool_name: &str, draft: Option<&ScriptDraft>) -> String {
    if let Some(draft) = draft {
        return format!("Tool: {} script", draft.interpreter);
    }
    let first = tool_name.lines().next().unwrap_or("").trim();
    let collapsed: String = first
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let name = if collapsed.is_empty() {
        "unknown_tool".to_string()
    } else {
        collapsed
    };
    let budget = MAX_LABEL_CHARS - "Tool: ".len();
    if name.chars().count() <= budget {
        format!("Tool: {name}")
    } else {
        format!("Tool: {}…", truncate_chars(&name, budget - 1))
    }
}

/// Deterministic intent pattern: a prompt asking for the first
/// row/line of the latest/last/newest file compiles to the
/// read-only `builtin.latest_file` -> `builtin.read_first_line`
/// chain instead of an agent task. Returns the inferred
/// `(directory, recursive)` param defaults (directory `"."` when
/// none is named). Pure string matching, no LLM.
pub fn latest_file_first_line_match(text: &str) -> Option<(String, bool)> {
    let lower = text.to_lowercase();
    let latest = ["latest", "last", "newest", "most recent", "most-recent"]
        .iter()
        .any(|w| lower.contains(w));
    let first = [
        "first row",
        "first line",
        "top row",
        "first record",
        "header row",
    ]
    .iter()
    .any(|w| lower.contains(w));
    if !latest || !first || !lower.contains("file") {
        return None;
    }
    let recursive = [
        "recursive",
        "recursively",
        "subdirectories",
        "subdirectory",
        "subfolders",
        "subfolder",
        "nested",
    ]
    .iter()
    .any(|w| lower.contains(w));
    Some((infer_directory(text), recursive))
}

fn infer_directory(text: &str) -> String {
    // Quoted/backticked path first: `data/inbox`, "data/inbox".
    for quote in ['`', '"', '\''] {
        let mut rest = text;
        while let Some(start) = rest.find(quote) {
            let after = &rest[start + quote.len_utf8()..];
            let Some(end) = after.find(quote) else { break };
            let cand = after[..end].trim();
            if valid_relative_dir(cand) && (cand.contains('/') || cand.contains('.')) {
                return cand.trim_end_matches('/').to_string();
            }
            rest = &after[end + quote.len_utf8()..];
        }
    }
    // "in/under/from <path>", "directory/folder <path>".
    const STOP: &[&str] = &[
        "the",
        "a",
        "an",
        "latest",
        "last",
        "newest",
        "most",
        "recent",
        "file",
        "files",
        "first",
        "row",
        "line",
        "workspace",
        "root",
        "current",
        "this",
        "that",
        "my",
        "directory",
        "folder",
    ];
    let words: Vec<&str> = text.split_whitespace().collect();
    for (i, w) in words.iter().enumerate() {
        let trigger = w
            .trim_matches(|c: char| !c.is_ascii_alphanumeric())
            .to_lowercase();
        if !matches!(
            trigger.as_str(),
            "in" | "under" | "from" | "directory" | "folder"
        ) {
            continue;
        }
        let mut j = i + 1;
        // Skip articles / "the directory" filler after a preposition.
        while j < words.len() {
            let t = words[j]
                .trim_matches(|c: char| !c.is_ascii_alphanumeric())
                .to_lowercase();
            if matches!(t.as_str(), "the" | "a" | "an" | "directory" | "folder") {
                j += 1;
            } else {
                break;
            }
        }
        if let Some(raw) = words.get(j) {
            let cand = raw.trim_matches(|c: char| {
                matches!(
                    c,
                    ',' | ';' | ':' | '?' | '!' | '(' | ')' | '[' | ']' | '"' | '\''
                )
            });
            let cand = cand.trim_end_matches('.');
            if !STOP.contains(&cand.to_lowercase().as_str()) && valid_relative_dir(cand) {
                return cand.trim_end_matches('/').to_string();
            }
        }
    }
    ".".to_string()
}

/// A workspace-relative directory candidate: no absolute paths, no
/// `..` escape, path characters only.
fn valid_relative_dir(cand: &str) -> bool {
    !cand.is_empty()
        && cand.len() <= 512
        && !cand.starts_with('/')
        && !cand.starts_with('~')
        && !cand.split('/').any(|seg| seg == "..")
        && cand
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'))
}

fn permissions_for(def: &TemplateDefinition) -> Vec<String> {
    permissions_for_with_handlers(def, &[])
}

fn permissions_for_with_handlers(
    def: &TemplateDefinition,
    extra: &[RegisteredHandler],
) -> Vec<String> {
    let mut perms: Vec<String> = Vec::new();
    let mut push = |p: &str| {
        if !perms.iter().any(|x| x == p) {
            perms.push(p.to_string());
        }
    };
    for t in &def.transitions {
        let script = extra.iter().find(|h| {
            h.spec.handler_key == t.handler_key
                && h.spec.schema_version == t.handler_schema_version
                && (t.handler_pin.is_none() || h.pin == t.handler_pin)
        });
        if let Some(handler) = script {
            push("script_handler");
            match handler.workspace_permission.as_str() {
                "read" => push("workspace_readonly"),
                "write" => push("workspace_write"),
                _ => {}
            }
            if handler.network {
                // Declared, recorded, not OS-enforced in v1.
                push("network_declared_not_enforced");
            }
            if handler.requires_approval() {
                push("approval_gates_apply");
            }
            if handler.spec.effect_class == EffectClass::ExternalNonIdempotent {
                push("external_effects");
            }
            continue;
        }
        match lookup_handler(&t.handler_key, t.handler_schema_version) {
            Some(spec) => match spec.effect_class {
                EffectClass::Pure => {}
                EffectClass::LocalIdempotent => {
                    push("local_idempotent_effects");
                    if matches!(
                        t.handler_key.as_str(),
                        "builtin.latest_file" | "builtin.read_first_line"
                    ) {
                        // Read-only under the run's workspace/
                        // worktree binding, which is the grant.
                        push("workspace_readonly");
                    }
                }
                EffectClass::ExternalNonIdempotent => {
                    push("external_effects");
                    if t.handler_key == "raxor.agent_task" {
                        push("acp_agent_task");
                        push("tool_use_via_agent");
                        push("approval_gates_apply");
                    }
                }
            },
            None => push("unregistered_executor"),
        }
    }
    perms
}

fn executors_for(def: &TemplateDefinition) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in &def.transitions {
        let key = format!("{}@{}", t.handler_key, t.handler_schema_version);
        if !out.contains(&key) {
            out.push(key);
        }
    }
    out
}

struct Pending {
    transition: TemplateTransition,
    classification: TransitionClassification,
}

const MATCH_STOPWORDS: &[&str] = &[
    "the", "a", "an", "to", "of", "for", "and", "or", "in", "on", "with", "from", "into", "please",
    "using", "use", "run", "execute", "perform", "step", "tool", "this", "that", "then", "it",
    "is", "are", "be", "by", "at", "as", "my", "me", "i", "we", "you",
];

fn match_tokens(text: &str) -> std::collections::HashSet<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| t.len() >= 2 && !MATCH_STOPWORDS.contains(t))
        .map(str::to_string)
        .collect()
}

/// Match free text (prompt / tool name + args) against existing
/// script handlers: tokens from handler name/key/tags score 2,
/// description tokens score 1. A replacement requires score >= 4,
/// at least 2 distinct matched tokens, and a unique best candidate
/// (ties stay agent tasks — ambiguity is never guessed).
pub fn match_script_handler<'a>(
    text: &str,
    extra: &'a [RegisteredHandler],
) -> Option<(&'a RegisteredHandler, u32, Vec<String>)> {
    let text_tokens = match_tokens(text);
    if text_tokens.is_empty() {
        return None;
    }
    let mut scored: Vec<(&RegisteredHandler, u32, Vec<String>)> = Vec::new();
    for handler in extra {
        if handler.pin.is_none() {
            continue;
        }
        let mut strong = match_tokens(&handler.name);
        strong.extend(match_tokens(&handler.spec.handler_key));
        for tag in &handler.tags {
            strong.extend(match_tokens(tag));
        }
        let weak = match_tokens(&handler.description);
        let mut matched: Vec<String> = Vec::new();
        let mut score = 0u32;
        for token in &text_tokens {
            if strong.contains(token) {
                score += 2;
                matched.push(token.clone());
            } else if weak.contains(token) {
                score += 1;
                matched.push(token.clone());
            }
        }
        if score >= 4 && matched.len() >= 2 {
            matched.sort();
            scored.push((handler, score, matched));
        }
    }
    scored.sort_by_key(|a| std::cmp::Reverse(a.1));
    match scored.as_slice() {
        [best] => Some((best.0, best.1, best.2.clone())),
        [best, second, ..] if best.1 > second.1 => Some((best.0, best.1, best.2.clone())),
        _ => None,
    }
}

fn script_classification(
    key: &str,
    handler: &RegisteredHandler,
    source_refs: Vec<Value>,
    annotations: Vec<Value>,
) -> TransitionClassification {
    // Classification is the registered handler's own class (the
    // handler that will actually run), so it can never downgrade it.
    let effect = handler.spec.effect_class;
    let review = handler.requires_approval();
    let mut reasons = Vec::new();
    if handler.mutating {
        reasons.push(format!(
            "script handler {} is mutating; durable approval gate applies at execution",
            handler.spec.handler_key
        ));
    }
    if handler.workspace_permission == "write" {
        reasons.push(format!(
            "script handler {} has workspace write permission; durable \
             approval gate applies at execution",
            handler.spec.handler_key
        ));
    }
    if effect == EffectClass::ExternalNonIdempotent {
        reasons.push(format!(
            "script handler {} has external non-idempotent effects; no blind retry",
            handler.spec.handler_key
        ));
    }
    let policy = if review {
        "approval gate before execution; no blind retry".to_string()
    } else if effect == EffectClass::Pure {
        "pure script handler: replay-safe".to_string()
    } else {
        "local idempotent script handler: bounded retry".to_string()
    };
    TransitionClassification {
        transition_key: key.into(),
        handler_key: handler.spec.handler_key.clone(),
        effect_class: effect,
        idempotency_policy: Some(policy),
        max_attempts: if review { 1 } else { 2 },
        requires_user_review: review,
        review_reasons: reasons,
        source_refs,
        annotations,
    }
}

fn script_transition(key: String, handler: &RegisteredHandler, args: Value) -> TemplateTransition {
    // Short diagram label: first line only, capped (handler names
    // come from registry metadata and are not trusted to be short).
    let raw_label = format!(
        "{} ({})",
        if handler.name.is_empty() {
            handler.spec.handler_key.clone()
        } else {
            handler.name.clone()
        },
        handler.spec.handler_key
    );
    let first_line = raw_label.lines().next().unwrap_or("").trim();
    let label = if first_line.chars().count() <= MAX_LABEL_CHARS {
        first_line.to_string()
    } else {
        format!("{}…", truncate_chars(first_line, MAX_LABEL_CHARS - 1))
    };
    TemplateTransition {
        key,
        label: Some(label),
        handler_key: handler.spec.handler_key.clone(),
        handler_schema_version: handler.spec.schema_version,
        args,
        guard: Guard::Always,
        join: JoinPolicyV1::default(),
        retry: RetrySpec {
            max_attempts: if handler.requires_approval() { 1 } else { 2 },
            backoff_ms: 0,
        },
        output_mappings: vec![],
        error_place: None,
        delay_ms: None,
        timeout_ms: None,
        resources: None,
        handler_pin: handler.pin.clone(),
    }
}

fn match_annotation(handler: &RegisteredHandler, score: u32, matched: &[String]) -> Value {
    json!({
        "note": format!(
            "matched existing script handler {} (score {score}, tokens {});              agent_task replaced and handler pinned",
            handler.spec.handler_key,
            matched.join(", ")
        ),
        "handler_key": handler.spec.handler_key,
        "handler_pin": handler.pin,
        "match_score": score,
        "matched_tokens": matched,
    })
}

/// Deterministically compile a resolved source scope into a
/// proposal. Errors are the full validation list (never a partial
/// executable definition).
pub fn compile_deterministic(
    source: &ResolvedSource,
    profile_id: Option<&str>,
) -> Result<CompiledProposal, Vec<TemplateError>> {
    compile_deterministic_with_handlers(source, profile_id, &[])
}

/// Like [`compile_deterministic`], but existing script handlers
/// from the owner's registries are preferred over agent tasks: a
/// prompt/tool step whose tokens match a handler (see
/// [`match_script_handler`] for the threshold) compiles to that
/// pinned script handler with classification from its
/// effect/mutating declaration (review when mutating/external).
/// The builtin latest-file pattern still wins over script matching
/// (it is the narrower deterministic pattern).
pub fn compile_deterministic_with_handlers(
    source: &ResolvedSource,
    profile_id: Option<&str>,
    extra: &[RegisteredHandler],
) -> Result<CompiledProposal, Vec<TemplateError>> {
    let mut errors = Vec::new();
    if source.messages.is_empty() {
        errors.push(err(
            "empty_source",
            "/source",
            "source scope has no messages",
        ));
        return Err(errors);
    }
    let profile = profile_id.unwrap_or("default");
    let mut warnings: Vec<String> = Vec::new();
    let mut params: Vec<ParamSpec> = Vec::new();
    let mut pending: Vec<Pending> = Vec::new();
    let mut annotations: Vec<Value> = Vec::new();
    let mut prompt_count = 0usize;
    let mut tool_count = 0usize;
    // Final assistant text (last assistant message with text).
    let final_text: Option<(String, Value)> = source
        .messages
        .iter()
        .rev()
        .filter(|m| m.role == "assistant")
        .find_map(|m| {
            let text_part = m.parts.iter().rev().find(|p| {
                p.part["type"] == "text"
                    && p.part["text"]
                        .as_str()
                        .is_some_and(|t| !t.trim().is_empty())
            });
            match text_part {
                Some(p) => Some((
                    p.part["text"].as_str().unwrap_or_default().to_string(),
                    part_ref(m, p),
                )),
                None if !m.text.trim().is_empty() => Some((
                    m.text.clone(),
                    json!({"message_id": m.id, "part_type": "text"}),
                )),
                None => None,
            }
        });

    // Deterministic intent pattern: a single user prompt asking
    // for the first row/line of the latest file, with no tool
    // calls to preserve, compiles to the read-only
    // latest_file -> read_first_line chain (no agent task, no
    // review flags). Anything else keeps the general compilation.
    {
        let user_prompts: Vec<(&SourceMessage, String)> = source
            .messages
            .iter()
            .filter(|m| m.role == "user")
            .map(|m| {
                let text = if !m.text.trim().is_empty() {
                    m.text.clone()
                } else {
                    m.parts
                        .iter()
                        .filter(|p| p.part["type"] == "text")
                        .filter_map(|p| p.part["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                (m, text)
            })
            .filter(|(_, t)| !t.trim().is_empty())
            .collect();
        let has_tool_calls = source
            .messages
            .iter()
            .any(|m| m.parts.iter().any(|p| p.part["type"] == "tool-call"));
        if user_prompts.len() == 1 && !has_tool_calls {
            let (msg, text) = &user_prompts[0];
            if let Some((directory, recursive)) = latest_file_first_line_match(text) {
                let mut definition = latest_file_first_row_definition(&directory, recursive);
                // Keep the source prompt as an editable parameter,
                // like every other deterministic compilation.
                definition.params.insert(
                    0,
                    ParamSpec {
                        name: "prompt".into(),
                        param_type: ParamType::String,
                        required: true,
                        default: (text.chars().count() <= MAX_PROMPT_CHARS).then(|| json!(text)),
                        description: Some(format!(
                            "User prompt from source message {} (edit before running to reuse)",
                            msg.id
                        )),
                    },
                );
                let mut annotations: Vec<Value> = Vec::new();
                for m in &source.messages {
                    for p in &m.parts {
                        if p.part["type"] == "reasoning" {
                            annotations.push(json!({
                                "message_id": m.id, "part_index": p.index,
                                "part_type": "reasoning",
                                "note": "reasoning is provenance only, not an executable step",
                                "excerpt": truncate_chars(
                                    p.part["text"].as_str().unwrap_or(""), 280),
                            }));
                        }
                    }
                }
                if let Some((final_answer, refr)) = &final_text {
                    let mut ann = refr.clone();
                    ann["note"] = json!(
                        "source final answer; provenance only — the deterministic \
                         chain recomputes the first line at run time"
                    );
                    ann["excerpt"] = json!(truncate_chars(final_answer, 280));
                    annotations.push(ann);
                }
                let classification = |key: &str, handler: &str, ann: Vec<Value>| {
                    // Derived from the registered handler, never
                    // hardcoded below it.
                    let effect = lookup_handler(handler, 1)
                        .map(|s| s.effect_class)
                        .unwrap_or(EffectClass::ExternalNonIdempotent);
                    TransitionClassification {
                        transition_key: key.into(),
                        handler_key: handler.into(),
                        effect_class: max_effect_class(EffectClass::LocalIdempotent, effect),
                        idempotency_policy: Some(
                            "read-only workspace access; the run's workspace/worktree \
                             binding is the authorization grant; idempotent, \
                             retry up to 2 attempts"
                                .into(),
                        ),
                        max_attempts: 2,
                        requires_user_review: false,
                        review_reasons: vec![],
                        source_refs: vec![json!({
                            "message_id": msg.id, "part_type": "user_message",
                        })],
                        annotations: ann,
                    }
                };
                validate_template(&definition)?;
                return Ok(CompiledProposal {
                    executors: executors_for(&definition),
                    permissions: permissions_for(&definition),
                    definition,
                    classifications: vec![
                        classification("latest_file", "builtin.latest_file", vec![]),
                        classification("read_first_line", "builtin.read_first_line", annotations),
                    ],
                    warnings: vec![format!(
                        "prompt matches the deterministic latest-file/first-line \
                         pattern; compiled to builtin.latest_file -> \
                         builtin.read_first_line with directory={directory:?} \
                         recursive={recursive} (editable params)"
                    )],
                });
            }
        }
    }

    let agent_transition = |key: String,
                            label: String,
                            instruction: String,
                            include_params: Vec<String>|
     -> TemplateTransition {
        TemplateTransition {
            key,
            label: Some(label),
            handler_key: "raxor.agent_task".into(),
            handler_schema_version: 1,
            args: json!({
                "profile_id": profile,
                "instruction": truncate_chars(&instruction, 8192),
                "context_policy": {
                    "include_params": include_params,
                    "history": {"mode": "none"},
                },
            }),
            guard: Guard::Always,
            join: JoinPolicyV1::default(),
            retry: RetrySpec {
                max_attempts: 1,
                backoff_ms: 0,
            },
            output_mappings: vec![],
            error_place: None,
            delay_ms: None,
            timeout_ms: None,
            resources: None,
            handler_pin: None,
        }
    };

    for m in &source.messages {
        if m.role == "user" {
            let text = if !m.text.trim().is_empty() {
                m.text.clone()
            } else {
                m.parts
                    .iter()
                    .filter(|p| p.part["type"] == "text")
                    .filter_map(|p| p.part["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            if text.trim().is_empty() {
                annotations.push(json!({
                    "message_id": m.id, "part_type": "user_message",
                    "note": "empty user message in scope; no parameter derived",
                }));
                continue;
            }
            prompt_count += 1;
            let name = if prompt_count == 1 {
                "prompt".to_string()
            } else {
                format!("prompt_{prompt_count}")
            };
            let default = if text.chars().count() <= MAX_PROMPT_CHARS {
                Some(json!(text))
            } else {
                warnings.push(format!(
                    "source prompt for parameter {name} exceeds {MAX_PROMPT_CHARS} chars; \
                     no default recorded, value required at run time"
                ));
                None
            };
            params.push(ParamSpec {
                name: name.clone(),
                param_type: ParamType::String,
                required: true,
                default,
                description: Some(format!(
                    "User prompt from source message {} (edit before running to reuse)",
                    m.id
                )),
            });
            if prompt_count > 1 {
                let key = format!("prompt_step_{prompt_count}");
                if let Some((handler, score, matched)) = match_script_handler(&text, extra) {
                    let mut ann = std::mem::take(&mut annotations);
                    ann.push(match_annotation(handler, score, &matched));
                    warnings.push(format!(
                        "follow-up prompt matched existing script handler {};                          compiled to the pinned handler instead of an agent task",
                        handler.spec.handler_key
                    ));
                    pending.push(Pending {
                        classification: script_classification(
                            &key,
                            handler,
                            vec![json!({
                                "message_id": m.id, "part_type": "user_message",
                            })],
                            ann,
                        ),
                        transition: script_transition(key, handler, json!({})),
                    });
                    continue;
                }
                let mut t = agent_transition(
                    key.clone(),
                    format!("Follow-up prompt ({name})"),
                    format!(
                        "Address the follow-up request in the {name} parameter, \
                         continuing from the previous steps' results."
                    ),
                    vec![name.clone()],
                );
                t.retry.max_attempts = 1;
                pending.push(Pending {
                    classification: TransitionClassification {
                        transition_key: key,
                        handler_key: "raxor.agent_task".into(),
                        effect_class: EffectClass::ExternalNonIdempotent,
                        idempotency_policy: Some(
                            "no blind retry: unknown external effects require \
                             reconciliation before any re-attempt"
                                .into(),
                        ),
                        max_attempts: 1,
                        requires_user_review: false,
                        review_reasons: vec![],
                        source_refs: vec![json!({
                            "message_id": m.id, "part_type": "user_message",
                        })],
                        annotations: std::mem::take(&mut annotations),
                    },
                    transition: t,
                });
            }
            continue;
        }
        // Assistant (or other) message parts, in persisted order.
        for p in &m.parts {
            match p.part["type"].as_str().unwrap_or("") {
                "tool-call" => {
                    tool_count += 1;
                    let tool_name = p.part["toolName"]
                        .as_str()
                        .unwrap_or("unknown_tool")
                        .to_string();
                    let mut redacted = false;
                    let args = sanitize_args(&p.part["args"], 0, &mut redacted);
                    let args_text = truncate_chars(&args.to_string(), MAX_INSTRUCTION_ARGS_CHARS);
                    // A shell/python/node script hiding in the tool
                    // name/args: recovered as a script_draft
                    // annotation (see ScriptDraft) and kept out of
                    // the diagram label.
                    let script_draft = detect_script_draft(&tool_name, &args);
                    let label = short_tool_label(&tool_name, script_draft.as_ref());
                    let display = label.strip_prefix("Tool: ").unwrap_or(&label).to_string();
                    let (tool_effect, mut review, _tool_policy) = classify_tool_name(&tool_name);
                    // Classification is max(tool, handler), never a
                    // downgrade: this transition executes via
                    // raxor.agent_task (external_non_idempotent), so
                    // a read-looking source tool still gets external
                    // / 1 attempt / no blind retry. The tool signal
                    // is preserved as an annotation below.
                    let handler_effect = lookup_handler("raxor.agent_task", 1)
                        .map(|s| s.effect_class)
                        .unwrap_or(EffectClass::ExternalNonIdempotent);
                    let effect = max_effect_class(tool_effect, handler_effect);
                    let policy = Some(if effect_rank(tool_effect) < effect_rank(handler_effect) {
                        format!(
                            "no blind retry: executes via raxor.agent_task ({}) \
                             even though the source tool looked {}; unknown \
                             external effects require reconciliation before \
                             any re-attempt",
                            effect_class_name(handler_effect),
                            effect_class_name(tool_effect),
                        )
                    } else {
                        "no blind retry: unknown external effects require \
                         reconciliation before any re-attempt"
                            .into()
                    });
                    let mut reasons: Vec<String> = Vec::new();
                    if review {
                        reasons.push(format!(
                            "tool {display} is not recognized as read-only or \
                             mutating; side effects unknown"
                        ));
                    }
                    if redacted {
                        review = true;
                        reasons.push(
                            "secret-shaped source argument values were redacted to \
                             secret references; supply real references before running"
                                .into(),
                        );
                        warnings.push(format!(
                            "tool {display}: secret-shaped arguments redacted in proposal"
                        ));
                    }
                    if p.part["isError"].as_bool() == Some(true) {
                        review = true;
                        reasons.push(
                            "source tool call failed; repeating it may not reproduce \
                             the source outcome"
                                .into(),
                        );
                    }
                    let max_attempts = match effect {
                        EffectClass::ExternalNonIdempotent => 1,
                        _ => 2,
                    };
                    let key = format!("tool_{tool_count}");
                    if let Some((handler, score, matched)) =
                        match_script_handler(&format!("{tool_name} {args_text}"), extra)
                    {
                        let mut ann = std::mem::take(&mut annotations);
                        ann.push(match_annotation(handler, score, &matched));
                        if redacted {
                            ann.push(json!({
                                "note": "secret-shaped source argument values were                                          redacted to secret references",
                            }));
                        }
                        warnings.push(format!(
                            "tool {display} matched existing script handler {};                              compiled to the pinned handler instead of an agent task",
                            handler.spec.handler_key
                        ));
                        let script_args = if args.is_object() {
                            args.clone()
                        } else {
                            json!({"value": args})
                        };
                        let mut classification =
                            script_classification(&key, handler, vec![part_ref(m, p)], ann);
                        if redacted || p.part["isError"].as_bool() == Some(true) {
                            classification.requires_user_review = true;
                            classification.review_reasons.push(
                                "source tool call had redacted arguments or failed;                                  review before publishing"
                                    .into(),
                            );
                        }
                        pending.push(Pending {
                            classification,
                            transition: script_transition(key, handler, script_args),
                        });
                        continue;
                    }
                    // Script/command text lives in the instruction
                    // (and the script_draft annotation), never in
                    // the label.
                    let script_section = match &script_draft {
                        Some(draft) => format!(
                            "The source tool ran this {} script:\n{}\n",
                            draft.language, draft.source
                        ),
                        None if tool_name != display => format!(
                            "Source tool name/command (truncated): {}\n",
                            truncate_chars(&tool_name, 512)
                        ),
                        None => String::new(),
                    };
                    let mut t = agent_transition(
                        key.clone(),
                        label,
                        format!(
                            "Perform the step the source conversation performed with \
                             tool \"{display}\" and arguments {args_text}. \
                             {script_section}\
                             The prompt parameter carries the original request; \
                             adapt paths/values to the current workspace instead of \
                             replaying blindly, and report what you did."
                        ),
                        vec!["prompt".into()],
                    );
                    t.retry.max_attempts = max_attempts;
                    let mut ann = std::mem::take(&mut annotations);
                    if effect_rank(tool_effect) < effect_rank(handler_effect) {
                        ann.push(json!({
                            "note": format!(
                                "source tool looked {} but the transition executes \
                                 via raxor.agent_task ({}); classification is the \
                                 max of the two and is never downgraded",
                                effect_class_name(tool_effect),
                                effect_class_name(handler_effect),
                            ),
                            "tool_effect_class": effect_class_name(tool_effect),
                            "handler_effect_class": effect_class_name(handler_effect),
                        }));
                    }
                    if let Some(draft) = &script_draft {
                        ann.push(json!({
                            "note": format!(
                                "detected a {} script in the source tool call; \
                                 carried as script_draft for the handler-registry \
                                 draft flow (review, adapt to the handler \
                                 stdin-envelope/JSON-stdout contract, commit and \
                                 sync, then revise this proposal to pin it). \
                                 Until then this transition executes via \
                                 raxor.agent_task, not as a script handler",
                                draft.language
                            ),
                            "script_draft": {
                                "language": draft.language,
                                "interpreter": draft.interpreter,
                                "source": draft.source,
                                "truncated": draft.truncated,
                            },
                        }));
                        warnings.push(format!(
                            "tool {display}: detected {} script in source tool \
                             call; carried as a script_draft annotation — create \
                             a script-handler draft from it to make this step \
                             deterministic, otherwise it runs as an agent task{}",
                            draft.language,
                            if draft.truncated {
                                " (recovered source may be truncated)"
                            } else {
                                ""
                            },
                        ));
                    }
                    pending.push(Pending {
                        classification: TransitionClassification {
                            transition_key: key,
                            handler_key: "raxor.agent_task".into(),
                            effect_class: effect,
                            idempotency_policy: policy,
                            max_attempts,
                            requires_user_review: review,
                            review_reasons: reasons,
                            source_refs: vec![part_ref(m, p)],
                            annotations: ann,
                        },
                        transition: t,
                    });
                }
                "reasoning" => annotations.push(json!({
                    "message_id": m.id, "part_index": p.index,
                    "part_type": "reasoning",
                    "note": "reasoning is provenance only, not an executable step",
                    "excerpt": truncate_chars(p.part["text"].as_str().unwrap_or(""), 280),
                })),
                "text" => {
                    // Final text is compiled below; intermediate text
                    // is an annotation on the next transition.
                    let is_final = final_text.as_ref().is_some_and(|(_, r)| {
                        r["message_id"] == m.id && r["part_index"].as_u64() == Some(p.index as u64)
                    });
                    if !is_final {
                        annotations.push(json!({
                            "message_id": m.id, "part_index": p.index,
                            "part_type": "text",
                            "note": "intermediate assistant text; provenance only",
                            "excerpt": truncate_chars(
                                p.part["text"].as_str().unwrap_or(""), 280),
                        }));
                    }
                }
                other => annotations.push(json!({
                    "message_id": m.id, "part_index": p.index,
                    "part_type": other,
                    "note": "non-executable part; provenance only",
                })),
            }
        }
        if m.parts.is_empty() && m.role == "assistant" && !m.text.trim().is_empty() {
            let is_final = final_text
                .as_ref()
                .is_some_and(|(_, r)| r["message_id"] == m.id);
            if !is_final {
                annotations.push(json!({
                    "message_id": m.id, "part_type": "text",
                    "note": "intermediate assistant text; provenance only",
                    "excerpt": truncate_chars(&m.text, 280),
                }));
            }
        }
    }

    if prompt_count == 0 && tool_count == 0 {
        errors.push(err(
            "empty_source",
            "/source",
            "source scope contains no user prompt or tool call to convert",
        ));
        return Err(errors);
    }
    if params.is_empty() {
        // Tool-only selection: still parameterize the request.
        params.push(ParamSpec {
            name: "prompt".into(),
            param_type: ParamType::String,
            required: true,
            default: None,
            description: Some(
                "Request these steps should serve (no user prompt in source scope)".into(),
            ),
        });
        warnings.push("no user prompt in source scope; prompt parameter has no default".into());
    }
    if pending.is_empty() {
        let key = "agent_step".to_string();
        let prompt_text = params
            .first()
            .and_then(|p| p.default.as_ref())
            .and_then(|d| d.as_str())
            .unwrap_or("")
            .to_string();
        if let Some((handler, score, matched)) = match_script_handler(&prompt_text, extra) {
            let mut ann = std::mem::take(&mut annotations);
            ann.push(match_annotation(handler, score, &matched));
            warnings.push(format!(
                "prompt matched existing script handler {}; compiled to the                  pinned handler instead of an agent task",
                handler.spec.handler_key
            ));
            pending.push(Pending {
                classification: script_classification(
                    &key,
                    handler,
                    source
                        .messages
                        .iter()
                        .filter(|m| m.role == "user")
                        .map(|m| json!({"message_id": m.id, "part_type": "user_message"}))
                        .collect(),
                    ann,
                ),
                transition: script_transition(key, handler, json!({})),
            });
        } else {
            pending.push(Pending {
                classification: TransitionClassification {
                    transition_key: key.clone(),
                    handler_key: "raxor.agent_task".into(),
                    effect_class: EffectClass::ExternalNonIdempotent,
                    idempotency_policy: Some(
                        "no blind retry: unknown external effects require \
                     reconciliation before any re-attempt"
                            .into(),
                    ),
                    max_attempts: 1,
                    requires_user_review: false,
                    review_reasons: vec![],
                    source_refs: source
                        .messages
                        .iter()
                        .filter(|m| m.role == "user")
                        .map(|m| json!({"message_id": m.id, "part_type": "user_message"}))
                        .collect(),
                    annotations: std::mem::take(&mut annotations),
                },
                transition: agent_transition(
                    key,
                    "Agent step (prompt)".into(),
                    "Execute the request in the prompt parameter and report the result.".into(),
                    vec!["prompt".into()],
                ),
            });
        }
    }
    if let Some((text, refr)) = &final_text {
        let key = "final_answer".to_string();
        pending.push(Pending {
            classification: TransitionClassification {
                transition_key: key.clone(),
                handler_key: "builtin.map".into(),
                effect_class: EffectClass::Pure,
                idempotency_policy: Some("pure: replay-safe".into()),
                max_attempts: 1,
                requires_user_review: false,
                review_reasons: vec![],
                source_refs: vec![refr.clone()],
                annotations: std::mem::take(&mut annotations),
            },
            transition: TemplateTransition {
                key,
                label: Some("Final answer (source example)".into()),
                handler_key: "builtin.map".into(),
                handler_schema_version: 1,
                args: json!({}),
                guard: Guard::Always,
                join: JoinPolicyV1::default(),
                retry: RetrySpec::default(),
                output_mappings: vec![Mapping {
                    to: "/source_final_answer_excerpt".into(),
                    from: None,
                    literal: Some(json!(truncate_chars(text, MAX_FINAL_EXCERPT_CHARS))),
                }],
                error_place: None,
                delay_ms: None,
                timeout_ms: None,
                resources: None,
                handler_pin: None,
            },
        });
    } else if !annotations.is_empty() {
        if let Some(last) = pending.last_mut() {
            last.classification.annotations.extend(annotations);
        }
    }

    if pending.len() > MAX_SOURCE_TRANSITIONS {
        errors.push(err(
            "source_too_large",
            "/source",
            format!(
                "source compiles to {} transitions; at most {MAX_SOURCE_TRANSITIONS} \
                 supported — select a narrower scope",
                pending.len()
            ),
        ));
        return Err(errors);
    }

    // Linear chain: start -> t1 -> p1 -> t2 -> ... -> done.
    let mut places = vec![TemplatePlace {
        key: "start".into(),
        label: Some("Start".into()),
        is_start: true,
        is_end: false,
        color_set: None,
    }];
    let mut arcs = Vec::new();
    let mut transitions = Vec::new();
    let mut classifications = Vec::new();
    let n = pending.len();
    for (i, p) in pending.into_iter().enumerate() {
        let from = if i == 0 {
            "start".to_string()
        } else {
            format!("after_{i}")
        };
        let to = if i + 1 == n {
            "done".to_string()
        } else {
            format!("after_{}", i + 1)
        };
        if i + 1 < n {
            places.push(TemplatePlace {
                key: to.clone(),
                label: None,
                is_start: false,
                is_end: false,
                color_set: None,
            });
        }
        arcs.push(TemplateArc {
            from,
            to: p.transition.key.clone(),
            read: false,
        });
        arcs.push(TemplateArc {
            from: p.transition.key.clone(),
            to,
            read: false,
        });
        transitions.push(p.transition);
        classifications.push(p.classification);
    }
    places.push(TemplatePlace {
        key: "done".into(),
        label: Some("Done".into()),
        is_start: false,
        is_end: true,
        color_set: None,
    });
    let definition = TemplateDefinition {
        schema_version: TEMPLATE_SCHEMA_VERSION.into(),
        params,
        places,
        transitions,
        arcs,
        bounds: TemplateBounds::default(),
        resource_policy: None,
    };
    validate_template_with_handlers(&definition, extra)?;
    Ok(CompiledProposal {
        executors: executors_for(&definition),
        permissions: permissions_for_with_handlers(&definition, extra),
        definition,
        classifications,
        warnings,
    })
}

const DEFINITION_KEYS: &[&str] = &[
    "schema_version",
    "params",
    "places",
    "transitions",
    "arcs",
    "bounds",
    "resource_policy",
];
const PARAM_KEYS: &[&str] = &["name", "type", "required", "default", "description"];
const PLACE_KEYS: &[&str] = &["key", "label", "is_start", "is_end", "color_set"];
const TRANSITION_KEYS: &[&str] = &[
    "key",
    "label",
    "handler_key",
    "handler_schema_version",
    "args",
    "guard",
    "join",
    "retry",
    "output_mappings",
    "error_place",
    "delay_ms",
    "timeout_ms",
    "resources",
    "handler_pin",
];
const ARC_KEYS: &[&str] = &["from", "to", "read"];

fn strict_keys(value: &Value, allowed: &[&str], path: &str, errors: &mut Vec<TemplateError>) {
    if let Some(obj) = value.as_object() {
        for k in obj.keys() {
            if !allowed.contains(&k.as_str()) {
                errors.push(err(
                    "unknown_field",
                    &format!("{path}/{k}"),
                    format!("field {k} is not part of the template schema"),
                ));
            }
        }
    }
}

fn effect_rank(e: EffectClass) -> u8 {
    match e {
        EffectClass::Pure => 0,
        EffectClass::LocalIdempotent => 1,
        EffectClass::ExternalNonIdempotent => 2,
    }
}

/// Validate an untrusted LLM-drafted definition (+ optional claimed
/// per-transition provenance) against the resolved source scope.
/// The draft is data, never code (§6.2): strict field allowlists,
/// full template validation, provenance refs must belong to the
/// scope, and a claimed effect class may upgrade but never
/// downgrade the registered handler's class. External transitions
/// without an idempotency policy are flagged for user review.
pub fn validate_llm_draft(
    source: &ResolvedSource,
    draft: &Value,
) -> Result<CompiledProposal, Vec<TemplateError>> {
    validate_llm_draft_with_handlers(source, draft, &[])
}

/// Like [`validate_llm_draft`], with script handlers available to
/// the draft: a transition naming a current script handler is
/// auto-pinned when the draft omits the pin (explicit stale pins
/// are rejected), classified from the handler's effect/mutating
/// declaration, and flagged for review when mutating/external.
pub fn validate_llm_draft_with_handlers(
    source: &ResolvedSource,
    draft: &Value,
    extra: &[RegisteredHandler],
) -> Result<CompiledProposal, Vec<TemplateError>> {
    let mut errors: Vec<TemplateError> = Vec::new();
    let definition_json = draft.get("definition").cloned().unwrap_or(Value::Null);
    if !definition_json.is_object() {
        errors.push(err(
            "draft_schema",
            "/definition",
            "LLM draft must carry a definition object",
        ));
        return Err(errors);
    }
    strict_keys(
        &definition_json,
        DEFINITION_KEYS,
        "/definition",
        &mut errors,
    );
    for (field, allowed) in [
        ("params", PARAM_KEYS),
        ("places", PLACE_KEYS),
        ("transitions", TRANSITION_KEYS),
        ("arcs", ARC_KEYS),
    ] {
        if let Some(items) = definition_json[field].as_array() {
            for (i, item) in items.iter().enumerate() {
                strict_keys(
                    item,
                    allowed,
                    &format!("/definition/{field}/{i}"),
                    &mut errors,
                );
            }
        }
    }
    let definition = match parse_template_with_handlers(&definition_json, extra) {
        Ok(mut d) => {
            // Auto-pin script transitions that omitted the pin;
            // ambiguous keys are an error, never a guess.
            for t in &mut d.transitions {
                if t.handler_pin.is_none()
                    && lookup_handler(&t.handler_key, t.handler_schema_version).is_none()
                {
                    let pins: Vec<&HandlerPin> = extra
                        .iter()
                        .filter(|h| {
                            h.spec.handler_key == t.handler_key
                                && h.spec.schema_version == t.handler_schema_version
                        })
                        .filter_map(|h| h.pin.as_ref())
                        .collect();
                    if pins.len() == 1 {
                        t.handler_pin = Some(pins[0].clone());
                    } else if pins.len() > 1 {
                        errors.push(err(
                            "handler_pin_required",
                            &format!("/definition/transitions/{}", t.key),
                            format!(
                                "script handler {} is ambiguous across registries;                                  an explicit handler_pin is required",
                                t.handler_key
                            ),
                        ));
                    }
                }
            }
            if let Err(mut e) = validate_template_with_handlers(&d, extra) {
                errors.append(&mut e);
            }
            Some(d)
        }
        Err(mut e) => {
            errors.append(&mut e);
            None
        }
    };
    // Claimed provenance: [{transition_key, source_refs,
    // effect_class?, idempotency_policy?}]
    let scope_refs: Vec<Value> = source.part_refs();
    let scope_messages: Vec<String> = source.message_ids();
    let mut claimed: std::collections::HashMap<String, Value> = Default::default();
    if let Some(items) = draft["transition_provenance"].as_array() {
        for (i, item) in items.iter().enumerate() {
            let path = format!("/transition_provenance/{i}");
            strict_keys(
                item,
                &[
                    "transition_key",
                    "source_refs",
                    "effect_class",
                    "idempotency_policy",
                ],
                &path,
                &mut errors,
            );
            let Some(key) = item["transition_key"].as_str() else {
                errors.push(err(
                    "draft_schema",
                    &path,
                    "transition_provenance entry needs transition_key",
                ));
                continue;
            };
            if let Some(def) = &definition {
                if def.transition(key).is_none() {
                    errors.push(err(
                        "unknown_transition",
                        &path,
                        format!("provenance names unknown transition {key}"),
                    ));
                }
            }
            if let Some(refs) = item["source_refs"].as_array() {
                for r in refs {
                    let mid = r["message_id"].as_str().unwrap_or("");
                    if !scope_messages.iter().any(|m| m == mid) {
                        errors.push(err(
                            "provenance_outside_scope",
                            &path,
                            format!("source ref message {mid} is outside the selected scope"),
                        ));
                        continue;
                    }
                    if let Some(idx) = r["part_index"].as_u64() {
                        let known = scope_refs.iter().any(|s| {
                            s["message_id"] == mid && s["part_index"].as_u64() == Some(idx)
                        });
                        if !known {
                            errors.push(err(
                                "provenance_outside_scope",
                                &path,
                                format!(
                                    "source ref {mid} part {idx} is outside the selected scope"
                                ),
                            ));
                        }
                    }
                }
            }
            claimed.insert(key.to_string(), item.clone());
        }
    } else if !draft["transition_provenance"].is_null() {
        errors.push(err(
            "draft_schema",
            "/transition_provenance",
            "transition_provenance must be an array",
        ));
    }
    let Some(definition) = definition else {
        return Err(errors);
    };
    let mut classifications = Vec::new();
    for t in &definition.transitions {
        let script = extra.iter().find(|h| {
            h.spec.handler_key == t.handler_key
                && h.spec.schema_version == t.handler_schema_version
                && (t.handler_pin.is_none() || h.pin == t.handler_pin)
        });
        let handler_effect = lookup_handler(&t.handler_key, t.handler_schema_version)
            .map(|s| s.effect_class)
            .or_else(|| script.map(|h| h.spec.effect_class))
            .unwrap_or(EffectClass::ExternalNonIdempotent);
        let claim = claimed.get(&t.key);
        let mut effect = handler_effect;
        let mut review = false;
        let mut reasons = Vec::new();
        if let Some(c) = claim {
            if let Some(claimed_effect) = c["effect_class"].as_str() {
                let parsed = match claimed_effect {
                    "pure" => Some(EffectClass::Pure),
                    "local_idempotent" => Some(EffectClass::LocalIdempotent),
                    "external_non_idempotent" => Some(EffectClass::ExternalNonIdempotent),
                    _ => None,
                };
                match parsed {
                    Some(e) if effect_rank(e) < effect_rank(handler_effect) => {
                        errors.push(err(
                            "effect_class_downgrade",
                            &format!("/transition_provenance/{}", t.key),
                            format!(
                                "transition {} is claimed as {claimed_effect}, but \
                                 its handler {} is registered as {} — a \
                                 classification may not claim to be safer than \
                                 the handler that will actually run, so this \
                                 draft is rejected. To fix it, set \
                                 transition_provenance effect_class for {} to \
                                 {} (or remove effect_class to use the handler's \
                                 class), or switch the transition to a handler \
                                 registered as {claimed_effect}",
                                t.key,
                                t.handler_key,
                                effect_class_name(handler_effect),
                                t.key,
                                effect_class_name(handler_effect),
                            ),
                        ));
                    }
                    Some(e) => effect = e,
                    None => errors.push(err(
                        "draft_schema",
                        &format!("/transition_provenance/{}", t.key),
                        format!("unknown effect_class {claimed_effect}"),
                    )),
                }
            }
        }
        let policy = claim
            .and_then(|c| c["idempotency_policy"].as_str())
            .map(|s| truncate_chars(s, 512))
            .or_else(|| match effect {
                EffectClass::Pure => Some("pure: replay-safe".into()),
                EffectClass::LocalIdempotent => Some("idempotent handler: bounded retry".into()),
                EffectClass::ExternalNonIdempotent => None,
            });
        if effect == EffectClass::ExternalNonIdempotent && policy.is_none() {
            review = true;
            reasons.push(
                "external non-idempotent transition without a declared \
                 retry/idempotency policy"
                    .into(),
            );
        }
        if let Some(handler) = script {
            if handler.mutating {
                review = true;
                reasons.push(format!(
                    "script handler {} is mutating; durable approval gate applies at execution",
                    handler.spec.handler_key
                ));
            }
            if effect == EffectClass::ExternalNonIdempotent {
                review = true;
                reasons.push(format!(
                    "script handler {} has external non-idempotent effects",
                    handler.spec.handler_key
                ));
            }
        }
        if claim.is_none() {
            review = true;
            reasons.push("no provenance claimed for this transition".into());
        }
        classifications.push(TransitionClassification {
            transition_key: t.key.clone(),
            handler_key: t.handler_key.clone(),
            effect_class: effect,
            idempotency_policy: policy,
            max_attempts: t.retry.max_attempts,
            requires_user_review: review,
            review_reasons: reasons,
            source_refs: claim
                .and_then(|c| c["source_refs"].as_array().cloned())
                .unwrap_or_default(),
            annotations: script
                .map(|h| {
                    vec![json!({
                        "note": format!(
                            "script handler {} pinned from registry",
                            h.spec.handler_key
                        ),
                        "handler_key": h.spec.handler_key,
                        "handler_pin": t.handler_pin,
                    })]
                })
                .unwrap_or_default(),
        });
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    Ok(CompiledProposal {
        executors: executors_for(&definition),
        permissions: permissions_for_with_handlers(&definition, extra),
        definition,
        classifications,
        warnings: vec![
            "LLM-drafted definition: untrusted authoring input, validated \
             deterministically; review classifications before publishing"
                .into(),
        ],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source() -> ResolvedSource {
        ResolvedSource {
            conversation_id: "conv1".into(),
            branch_id: Some("main".into()),
            scope_kind: "prompt_unit".into(),
            messages: vec![
                SourceMessage {
                    id: "m1".into(),
                    role: "user".into(),
                    branch_id: Some("main".into()),
                    run_id: None,
                    sequence: 1,
                    text: "Fix the failing test".into(),
                    parts: vec![],
                },
                SourceMessage {
                    id: "m2".into(),
                    role: "assistant".into(),
                    branch_id: Some("main".into()),
                    run_id: Some("r1".into()),
                    sequence: 2,
                    text: "Done".into(),
                    parts: vec![
                        SourcePart {
                            index: 0,
                            part: json!({"type":"reasoning","text":"look first"}),
                        },
                        SourcePart {
                            index: 1,
                            part: json!({"type":"tool-call","toolCallId":"tc1",
                                "toolName":"read_file","args":{"path":"src/lib.rs"}}),
                        },
                        SourcePart {
                            index: 2,
                            part: json!({"type":"tool-call","toolCallId":"tc2",
                                "toolName":"shell_exec",
                                "args":{"cmd":"cargo test","api_key":"sk-secret"}}),
                        },
                        SourcePart {
                            index: 3,
                            part: json!({"type":"tool-call","toolCallId":"tc3",
                                "toolName":"frobnicate","args":{}}),
                        },
                        SourcePart {
                            index: 4,
                            part: json!({"type":"text","text":"Done, tests pass"}),
                        },
                    ],
                },
            ],
        }
    }

    #[test]
    fn deterministic_compile_prompt_params_tools_provenance() {
        let src = source();
        let compiled = compile_deterministic(&src, None).unwrap();
        let def = &compiled.definition;
        assert_eq!(def.params.len(), 1);
        assert_eq!(def.params[0].name, "prompt");
        assert_eq!(def.params[0].default, Some(json!("Fix the failing test")));
        let keys: Vec<&str> = def.transitions.iter().map(|t| t.key.as_str()).collect();
        assert_eq!(keys, ["tool_1", "tool_2", "tool_3", "final_answer"]);
        // Reasoning folded as annotation on first tool transition
        // (plus the tool-vs-handler effect annotation below).
        assert_eq!(compiled.classifications[0].annotations.len(), 2);
        assert_eq!(
            compiled.classifications[0].annotations[0]["part_type"],
            json!("reasoning")
        );
        // Provenance refs carry exact ids.
        let r = &compiled.classifications[0].source_refs[0];
        assert_eq!(r["message_id"], json!("m2"));
        assert_eq!(r["part_index"], json!(1));
        assert_eq!(r["tool_call_id"], json!("tc1"));
        // Classifications are max(tool, handler): every tool step
        // runs via raxor.agent_task (external_non_idempotent), so
        // even the read-looking tool is external / 1 attempt / no
        // blind retry — never a downgrade of the handler. The
        // read-only tool signal survives as an annotation.
        assert_eq!(
            compiled.classifications[0].effect_class,
            EffectClass::ExternalNonIdempotent
        );
        assert_eq!(compiled.classifications[0].max_attempts, 1);
        assert_eq!(def.transitions[0].retry.max_attempts, 1);
        assert!(compiled.classifications[0]
            .idempotency_policy
            .as_deref()
            .is_some_and(|p| p.contains("no blind retry") && p.contains("local_idempotent")));
        assert_eq!(
            compiled.classifications[0].annotations[1]["tool_effect_class"],
            json!("local_idempotent")
        );
        assert_eq!(
            compiled.classifications[0].annotations[1]["handler_effect_class"],
            json!("external_non_idempotent")
        );
        assert_eq!(
            compiled.classifications[1].effect_class,
            EffectClass::ExternalNonIdempotent
        );
        assert!(compiled.classifications[1].requires_user_review); // redacted secret
        assert!(compiled.classifications[2].requires_user_review);
        assert!(compiled.classifications[2]
            .idempotency_policy
            .as_deref()
            .is_some_and(|p| p.contains("no blind retry")));
        assert_eq!(compiled.classifications[3].effect_class, EffectClass::Pure);
        // Secret never embedded.
        let text = serde_json::to_string(def).unwrap();
        assert!(!text.contains("sk-secret"), "{text}");
        assert!(compiled
            .permissions
            .contains(&"external_effects".to_string()));
        assert!(compiled
            .executors
            .contains(&"raxor.agent_task@1".to_string()));
        // Deterministic: same source, same hash + definition.
        let again = compile_deterministic(&src, None).unwrap();
        assert_eq!(again.definition, compiled.definition);
        assert_eq!(src.content_hash(), src.clone().content_hash());
        let mut changed = src.clone();
        changed.messages[0].text = "other".into();
        assert_ne!(changed.content_hash(), src.content_hash());
    }

    #[test]
    fn smallest_file_heredoc_tool_compiles_without_downgrade() {
        // LI scenario: "find smallest file in workspace and print
        // first row", executed by the agent as a python3 heredoc
        // whose whole command surfaced as the tool name. The
        // script reads as read-only (find/read), but the compiled
        // transition runs via raxor.agent_task, so classification
        // must be external — the compiler's own output must
        // survive the UI round-tripping it back as an llm_draft.
        let command = "python3 - <<'PY'\n\
            # find smallest file in workspace, read its first row\n\
            import os\n\
            files = [os.path.join(r, f) for r, _, fs in os.walk('.') for f in fs]\n\
            smallest = min(files, key=os.path.getsize)\n\
            print(open(smallest).readline())\n\
            PY";
        let src = ResolvedSource {
            conversation_id: "conv-li".into(),
            branch_id: Some("main".into()),
            scope_kind: "prompt_unit".into(),
            messages: vec![
                SourceMessage {
                    id: "m1".into(),
                    role: "user".into(),
                    branch_id: Some("main".into()),
                    run_id: None,
                    sequence: 1,
                    text: "find smallest file in workspace and print first row".into(),
                    parts: vec![],
                },
                SourceMessage {
                    id: "m2".into(),
                    role: "assistant".into(),
                    branch_id: Some("main".into()),
                    run_id: Some("r1".into()),
                    sequence: 2,
                    text: "a,b,c".into(),
                    parts: vec![
                        SourcePart {
                            index: 0,
                            part: json!({"type":"tool-call","toolCallId":"tc1",
                                "toolName": command,
                                "args":{"command": command}}),
                        },
                        SourcePart {
                            index: 1,
                            part: json!({"type":"text","text":"a,b,c"}),
                        },
                    ],
                },
            ],
        };
        // The tool alone looks read-only — that was the bug input.
        assert_eq!(classify_tool_name(command).0, EffectClass::LocalIdempotent);
        let compiled = compile_deterministic(&src, None).unwrap();
        let def = &compiled.definition;
        let keys: Vec<&str> = def.transitions.iter().map(|t| t.key.as_str()).collect();
        assert_eq!(keys, ["tool_1", "final_answer"]);
        let tool = &def.transitions[0];
        assert_eq!(tool.handler_key, "raxor.agent_task");
        // Short, script-free label; script stays in instruction.
        assert_eq!(tool.label.as_deref(), Some("Tool: python3 script"));
        assert!(tool.label.as_ref().unwrap().chars().count() <= 48);
        assert!(!tool.label.as_ref().unwrap().contains("import"));
        assert!(tool.args["instruction"]
            .as_str()
            .unwrap()
            .contains("smallest = min(files"));
        assert_eq!(tool.retry.max_attempts, 1);
        // Classification: external, 1 attempt, no blind retry, with
        // the recovered script as a script_draft annotation.
        let class = &compiled.classifications[0];
        assert_eq!(class.effect_class, EffectClass::ExternalNonIdempotent);
        assert_eq!(class.max_attempts, 1);
        assert!(class
            .idempotency_policy
            .as_deref()
            .is_some_and(|p| p.contains("no blind retry")));
        let draft = class
            .annotations
            .iter()
            .find_map(|a| a.get("script_draft"))
            .expect("script_draft annotation");
        assert_eq!(draft["language"], json!("python"));
        assert!(draft["source"].as_str().unwrap().contains("import os"));
        assert!(!draft["source"].as_str().unwrap().contains("<<'PY'"));
        assert!(compiled.warnings.iter().any(|w| w.contains("script_draft")));
        // Round-trip: the exact proposalDraftJson shape the UI
        // sends back on revise/propose must validate.
        let round_trip = json!({
            "definition": serde_json::to_value(def).unwrap(),
            "transition_provenance": compiled.classifications.iter().map(|c| json!({
                "transition_key": c.transition_key,
                "effect_class": effect_class_name(c.effect_class),
                "source_refs": c.source_refs,
            })).collect::<Vec<_>>(),
        });
        let validated = validate_llm_draft(&src, &round_trip).unwrap();
        assert_eq!(
            validated.classifications[0].effect_class,
            EffectClass::ExternalNonIdempotent
        );
        // A genuine downgrade claim is still rejected, with a
        // human-readable explanation of claimed vs handler.
        let mut downgraded = round_trip.clone();
        downgraded["transition_provenance"][0]["effect_class"] = json!("local_idempotent");
        let errors = validate_llm_draft(&src, &downgraded).unwrap_err();
        let downgrade = errors
            .iter()
            .find(|e| e.code == "effect_class_downgrade")
            .expect("downgrade error");
        assert_eq!(downgrade.path, "/transition_provenance/tool_1");
        assert!(downgrade.message.contains("claimed as local_idempotent"));
        assert!(downgrade.message.contains("raxor.agent_task"));
        assert!(downgrade
            .message
            .contains("registered as external_non_idempotent"));
        assert!(downgrade.message.contains("To fix it"));
    }

    #[test]
    fn script_detection_and_label_sanitizing() {
        let bash =
            detect_script_draft("shell", &json!({"command": "bash -c 'ls -la | head'"})).unwrap();
        assert_eq!(bash.language, "bash");
        assert_eq!(bash.source, "ls -la | head");
        assert_eq!(short_tool_label("shell", Some(&bash)), "Tool: bash script");
        let node = detect_script_draft("shell", &json!({"command": "node -e \"console.log(1)\""}))
            .unwrap();
        assert_eq!(node.language, "typescript");
        assert_eq!(node.interpreter, "node");
        assert_eq!(node.source, "console.log(1)");
        let heredoc =
            detect_script_draft("shell", &json!({"command": "bash <<'EOS'\necho hi\nEOS"}))
                .unwrap();
        assert_eq!(heredoc.language, "bash");
        assert_eq!(heredoc.source, "echo hi");
        let compound = detect_script_draft(
            "shell",
            &json!({"command": "cd workspace && python3 - <<'PY'\nprint(1)\nPY"}),
        )
        .unwrap();
        assert_eq!(compound.language, "python");
        assert_eq!(compound.source, "print(1)");
        // Plain commands and file-writing heredocs are not scripts.
        assert!(detect_script_draft("shell", &json!({"command": "ls -la"})).is_none());
        assert!(detect_script_draft(
            "shell",
            &json!({"command": "cat > out.txt <<'EOF'\nhi\nEOF"})
        )
        .is_none());
        // Long / multi-line tool names collapse to a short label.
        let label = short_tool_label(
            "some_extremely_long_tool_name_that_goes_on_and_on_and_on\nsecond line",
            None,
        );
        assert!(label.chars().count() <= 48, "{label}");
        assert!(!label.contains("second"));
        assert_eq!(short_tool_label("read_file", None), "Tool: read_file");
    }

    #[test]
    fn prompt_only_source_single_agent_step() {
        let src = ResolvedSource {
            conversation_id: "c".into(),
            branch_id: None,
            scope_kind: "selected".into(),
            messages: vec![SourceMessage {
                id: "m1".into(),
                role: "user".into(),
                branch_id: None,
                run_id: None,
                sequence: 1,
                text: "Summarize".into(),
                parts: vec![],
            }],
        };
        let compiled = compile_deterministic(&src, Some("prof")).unwrap();
        assert_eq!(compiled.definition.transitions.len(), 1);
        assert_eq!(
            compiled.definition.transitions[0].args["profile_id"],
            json!("prof")
        );
        assert_eq!(
            compiled.definition.transitions[0].args["context_policy"]["include_params"],
            json!(["prompt"])
        );
    }

    #[test]
    fn latest_file_first_line_pattern_compiles_deterministically() {
        let mk = |text: &str| ResolvedSource {
            conversation_id: "c".into(),
            branch_id: None,
            scope_kind: "prompt_unit".into(),
            messages: vec![
                SourceMessage {
                    id: "m1".into(),
                    role: "user".into(),
                    branch_id: None,
                    run_id: None,
                    sequence: 1,
                    text: text.into(),
                    parts: vec![],
                },
                SourceMessage {
                    id: "m2".into(),
                    role: "assistant".into(),
                    branch_id: None,
                    run_id: Some("r1".into()),
                    sequence: 2,
                    text: "header,row".into(),
                    parts: vec![SourcePart {
                        index: 0,
                        part: json!({"type":"text","text":"header,row"}),
                    }],
                },
            ],
        };
        // Directory inferred from the prompt; no agent task, no
        // review flags, read-only local-idempotent classifications.
        let compiled = compile_deterministic(
            &mk("Show the first row of the latest file in data/inbox"),
            None,
        )
        .unwrap();
        let def = &compiled.definition;
        let keys: Vec<&str> = def.transitions.iter().map(|t| t.key.as_str()).collect();
        assert_eq!(keys, ["latest_file", "read_first_line"]);
        assert_eq!(def.transitions[0].handler_key, "builtin.latest_file");
        assert_eq!(def.transitions[1].handler_key, "builtin.read_first_line");
        let dir = def.params.iter().find(|p| p.name == "directory").unwrap();
        assert_eq!(dir.default, Some(json!("data/inbox")));
        let rec = def.params.iter().find(|p| p.name == "recursive").unwrap();
        assert_eq!(rec.default, Some(json!(false)));
        assert!(compiled
            .classifications
            .iter()
            .all(|c| c.effect_class == EffectClass::LocalIdempotent
                && !c.requires_user_review
                && c.idempotency_policy.is_some()));
        assert!(compiled
            .permissions
            .contains(&"workspace_readonly".to_string()));
        assert!(!compiled
            .permissions
            .contains(&"external_effects".to_string()));
        // Source final answer is provenance, not an executable step.
        assert_eq!(compiled.classifications[1].annotations.len(), 1);

        // No directory named -> "."; recursive wording flips the
        // recursive default; quoted paths are inferred.
        let compiled = compile_deterministic(
            &mk("What is the first line of the newest file, searching recursively?"),
            None,
        )
        .unwrap();
        let def = &compiled.definition;
        assert_eq!(
            def.params
                .iter()
                .find(|p| p.name == "directory")
                .unwrap()
                .default,
            Some(json!("."))
        );
        assert_eq!(
            def.params
                .iter()
                .find(|p| p.name == "recursive")
                .unwrap()
                .default,
            Some(json!(true))
        );
        assert_eq!(
            latest_file_first_line_match("first row of the last file in `reports/2026`"),
            Some(("reports/2026".to_string(), false))
        );
        // Escaping / absolute directories are never inferred.
        assert_eq!(
            latest_file_first_line_match("first line of the latest file in ../secret"),
            Some((".".to_string(), false))
        );
        // Non-matching prompts keep the general compilation.
        assert!(latest_file_first_line_match("Summarize the latest file").is_none());
        assert!(latest_file_first_line_match("Show the first line of README").is_none());
        let compiled = compile_deterministic(&mk("Summarize the latest file"), None).unwrap();
        assert_eq!(
            compiled.definition.transitions[0].handler_key,
            "raxor.agent_task"
        );
    }

    #[test]
    fn empty_and_oversized_sources_list_errors() {
        let empty = ResolvedSource {
            conversation_id: "c".into(),
            branch_id: None,
            scope_kind: "branch".into(),
            messages: vec![],
        };
        let e = compile_deterministic(&empty, None).unwrap_err();
        assert_eq!(e[0].code, "empty_source");
    }

    #[test]
    fn llm_draft_validated_untrusted() {
        let src = source();
        let good = json!({
            "definition": {
                "schema_version": TEMPLATE_SCHEMA_VERSION,
                "params": [{"name":"prompt","type":"string","required":true}],
                "places": [{"key":"start","is_start":true},{"key":"done","is_end":true}],
                "transitions": [{"key":"agent","handler_key":"raxor.agent_task",
                    "args":{"profile_id":"default","instruction":"do it",
                            "context_policy":{"include_params":["prompt"]}}}],
                "arcs": [{"from":"start","to":"agent"},{"from":"agent","to":"done"}]
            },
            "transition_provenance": [{
                "transition_key": "agent",
                "source_refs": [{"message_id":"m2","part_index":1,"tool_call_id":"tc1"}],
                "idempotency_policy": "no blind retry; reconcile unknown effects"
            }]
        });
        let compiled = validate_llm_draft(&src, &good).unwrap();
        assert_eq!(
            compiled.classifications[0].effect_class,
            EffectClass::ExternalNonIdempotent
        );
        assert!(!compiled.classifications[0].requires_user_review);

        // Downgrade claim + out-of-scope provenance + unknown field
        // are all listed, nothing accepted.
        let mut bad = good.clone();
        bad["definition"]["transitions"][0]["evil"] = json!("rm -rf");
        bad["transition_provenance"][0]["effect_class"] = json!("pure");
        bad["transition_provenance"][0]["source_refs"] =
            json!([{"message_id":"elsewhere","part_index":0}]);
        let errors = validate_llm_draft(&src, &bad).unwrap_err();
        let codes: Vec<&str> = errors.iter().map(|e| e.code.as_str()).collect();
        assert!(codes.contains(&"unknown_field"), "{codes:?}");
        assert!(codes.contains(&"effect_class_downgrade"), "{codes:?}");
        assert!(codes.contains(&"provenance_outside_scope"), "{codes:?}");

        // External without policy -> review flag, still a proposal.
        let mut no_policy = good.clone();
        no_policy["transition_provenance"][0]
            .as_object_mut()
            .unwrap()
            .remove("idempotency_policy");
        let compiled = validate_llm_draft(&src, &no_policy).unwrap();
        assert!(compiled.classifications[0].requires_user_review);
    }
    fn script_handler_fixture(mutating: bool) -> RegisteredHandler {
        RegisteredHandler {
            spec: HandlerSpec {
                handler_key: "com.example.text.word_count".into(),
                schema_version: 1,
                input_schema: json!({"type": "object"}),
                output_schema: json!({"type": "object"}),
                effect_class: EffectClass::Pure,
                supports_cancel: true,
                retryable_error_classes: vec![],
            },
            pin: Some(HandlerPin {
                registry_id: "repo1".into(),
                version: "1.0.0".into(),
                commit_sha: "abc123".into(),
                source_hash: "deadbeef".into(),
            }),
            mutating,
            name: "word-count".into(),
            description: "Count words in text".into(),
            tags: vec!["text".into()],
            workspace_permission: "none".into(),
            network: false,
        }
    }

    #[test]
    fn conversion_prefers_existing_script_handler() {
        let src = ResolvedSource {
            conversation_id: "c".into(),
            branch_id: None,
            scope_kind: "prompt_unit".into(),
            messages: vec![SourceMessage {
                id: "m1".into(),
                role: "user".into(),
                branch_id: None,
                run_id: None,
                sequence: 1,
                text: "Count the words in this text please".into(),
                parts: vec![],
            }],
        };
        let handlers = vec![script_handler_fixture(false)];
        let compiled = compile_deterministic_with_handlers(&src, None, &handlers).unwrap();
        let t = &compiled.definition.transitions[0];
        assert_eq!(t.handler_key, "com.example.text.word_count");
        assert_eq!(t.handler_pin.as_ref().unwrap().commit_sha, "abc123");
        assert!(!compiled.classifications[0].requires_user_review);
        assert!(compiled.permissions.iter().any(|p| p == "script_handler"));
        // Below threshold: stays an agent task.
        let mut src2 = src.clone();
        src2.messages[0].text = "Write a poem about the sea".into();
        let compiled = compile_deterministic_with_handlers(&src2, None, &handlers).unwrap();
        assert_eq!(
            compiled.definition.transitions[0].handler_key,
            "raxor.agent_task"
        );
        // Mutating handler: review flagged.
        let handlers = vec![script_handler_fixture(true)];
        let compiled = compile_deterministic_with_handlers(&src, None, &handlers).unwrap();
        assert!(compiled.classifications[0].requires_user_review);
        // LLM draft naming the script handler auto-pins.
        let draft = json!({
            "definition": {
                "schema_version": TEMPLATE_SCHEMA_VERSION,
                "params": [{"name":"prompt","type":"string","required":true}],
                "places": [{"key":"start","is_start":true},{"key":"done","is_end":true}],
                "transitions": [{"key":"count","handler_key":"com.example.text.word_count","args":{}}],
                "arcs": [{"from":"start","to":"count"},{"from":"count","to":"done"}]
            },
            "transition_provenance": [{
                "transition_key": "count",
                "source_refs": [{"message_id":"m1"}]
            }]
        });
        let compiled = validate_llm_draft_with_handlers(&src, &draft, &handlers).unwrap();
        assert!(compiled.definition.transitions[0].handler_pin.is_some());
        assert!(compiled.classifications[0].requires_user_review);
    }
}
