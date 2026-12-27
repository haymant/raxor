//! Workflow DSL v1 (docs/RSI-PLAN.md §2–§3, Wave 1).
//!
//! Hand-written lexer + recursive-descent parser. The DSL is an optional
//! authoring surface: it compiles to the existing Petri template IR
//! (`TemplateDefinition`, schema `raxor.workflow-template.v1`) plus a
//! contracts sidecar, serialised together as `raxor.workflow-ir.v1` JSON
//! (schema: `schemas/raxor-workflow-ir.v1.schema.json`). The IR JSON is the
//! language-agnostic contract; SDK builders (e.g. `sdk/python/`) emit the
//! same shape without the DSL (CORBA lesson, RSI-PLAN §10).
//!
//! Structured composition (`seq`/`parallel`/`choice`) lowers to explicit
//! places/transitions/arcs; `parallel` gets explicit `builtin.map` fork and
//! `builtin.join` transitions (a token in one place is competition, not
//! fork). The decompiler emits the explicit `net { … }` form, which is
//! canonical: `compile(decompile(def)) == def` for DSL-expressible
//! definitions. Unrepresentable fields (`resources`, `resource_policy`)
//! decompile as labelled comments, never silently dropped.
//!
//! Known Wave-1 gaps (RSI-PLAN §12): `subworkflow` compiles to the
//! not-yet-registered `raxor.subworkflow` handler (Wave 4); `params.x` arg
//! values compile to `{"$param": "x"}` placeholders the executor does not
//! resolve yet (Wave 3); effects are spelling-checked here, cross-checked
//! against the handler registry at publish (Wave 3); `ensures` is a
//! declaration until runtime monitoring lands (Wave 3).

use crate::template::{
    Guard, HandlerPin, JoinPolicyV1, Mapping, OnAllFailed, OnFailure, OnQuorumUnreachable,
    ParamSpec, ParamType, RetrySpec, TemplateArc, TemplateBounds, TemplateDefinition,
    TemplatePlace, TemplateTransition, TEMPLATE_SCHEMA_VERSION,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::fmt;

pub const IR_SCHEMA_VERSION: &str = "raxor.workflow-ir.v1";
pub const SUBWORKFLOW_HANDLER: &str = "raxor.subworkflow";
pub const AGENT_TASK_HANDLER: &str = "raxor.agent_task";

/// Declared effect atoms accepted in `effects [...]` clauses.
pub const EFFECT_ATOMS: &[&str] = &[
    "pure",
    "local_idempotent",
    "external_non_idempotent",
    "fs.read",
    "fs.write",
    "network",
    "gpu",
    "approval",
];

#[derive(Debug, Clone, PartialEq)]
pub struct DslError {
    pub message: String,
    pub line: usize,
    pub col: usize,
}
impl fmt::Display for DslError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}: {}", self.line, self.col, self.message)
    }
}
impl std::error::Error for DslError {}

/// Contract expression: same discriminated AST shape as `Guard`, with
/// JSON-Pointer paths rooted at `/params`, `/tokens/<place>` (requires) or
/// `/output`, `/params` (ensures).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ContractExpr {
    #[default]
    Always,
    Exists {
        path: String,
    },
    Eq {
        path: String,
        value: Value,
    },
    Neq {
        path: String,
        value: Value,
    },
    In {
        path: String,
        values: Vec<Value>,
    },
    Gt {
        path: String,
        value: f64,
    },
    Lt {
        path: String,
        value: f64,
    },
    AllOf {
        args: Vec<ContractExpr>,
    },
    AnyOf {
        args: Vec<ContractExpr>,
    },
    Not {
        arg: Box<ContractExpr>,
    },
}

impl ContractExpr {
    /// Guard projection: only `/params` and `/tokens` roots are
    /// guard-expressible (the runtime `EvalContext` roots).
    pub fn to_guard(&self) -> Option<Guard> {
        fn rooted(p: &str) -> bool {
            p == "/params" || p.starts_with("/params/") || p.starts_with("/tokens/")
        }
        Some(match self {
            ContractExpr::Always => Guard::Always,
            ContractExpr::Exists { path } if rooted(path) => Guard::Exists { path: path.clone() },
            ContractExpr::Eq { path, value } if rooted(path) => Guard::Eq {
                path: path.clone(),
                value: value.clone(),
            },
            ContractExpr::Neq { path, value } if rooted(path) => Guard::Neq {
                path: path.clone(),
                value: value.clone(),
            },
            ContractExpr::In { path, values } if rooted(path) => Guard::In {
                path: path.clone(),
                values: values.clone(),
            },
            ContractExpr::Gt { path, value } if rooted(path) => Guard::Gt {
                path: path.clone(),
                value: *value,
            },
            ContractExpr::Lt { path, value } if rooted(path) => Guard::Lt {
                path: path.clone(),
                value: *value,
            },
            ContractExpr::AllOf { args } => Guard::AllOf {
                args: args
                    .iter()
                    .map(|a| a.to_guard())
                    .collect::<Option<Vec<_>>>()?,
            },
            ContractExpr::AnyOf { args } => Guard::AnyOf {
                args: args
                    .iter()
                    .map(|a| a.to_guard())
                    .collect::<Option<Vec<_>>>()?,
            },
            ContractExpr::Not { arg } => Guard::Not {
                arg: Box::new(arg.to_guard()?),
            },
            _ => return None,
        })
    }
    pub fn from_guard(g: &Guard) -> ContractExpr {
        match g {
            Guard::Always => ContractExpr::Always,
            Guard::Exists { path } => ContractExpr::Exists { path: path.clone() },
            Guard::Eq { path, value } => ContractExpr::Eq {
                path: path.clone(),
                value: value.clone(),
            },
            Guard::Neq { path, value } => ContractExpr::Neq {
                path: path.clone(),
                value: value.clone(),
            },
            Guard::In { path, values } => ContractExpr::In {
                path: path.clone(),
                values: values.clone(),
            },
            Guard::Gt { path, value } => ContractExpr::Gt {
                path: path.clone(),
                value: *value,
            },
            Guard::Lt { path, value } => ContractExpr::Lt {
                path: path.clone(),
                value: *value,
            },
            Guard::AllOf { args } => ContractExpr::AllOf {
                args: args.iter().map(Self::from_guard).collect(),
            },
            Guard::AnyOf { args } => ContractExpr::AnyOf {
                args: args.iter().map(Self::from_guard).collect(),
            },
            Guard::Not { arg } => ContractExpr::Not {
                arg: Box::new(Self::from_guard(arg)),
            },
        }
    }
    fn paths(&self, out: &mut Vec<String>) {
        match self {
            ContractExpr::Exists { path }
            | ContractExpr::Eq { path, .. }
            | ContractExpr::Neq { path, .. }
            | ContractExpr::In { path, .. }
            | ContractExpr::Gt { path, .. }
            | ContractExpr::Lt { path, .. } => out.push(path.clone()),
            ContractExpr::AllOf { args } | ContractExpr::AnyOf { args } => {
                args.iter().for_each(|a| a.paths(out))
            }
            ContractExpr::Not { arg } => arg.paths(out),
            ContractExpr::Always => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct TransitionContract {
    pub transition: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires: Option<ContractExpr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ensures: Option<ContractExpr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effects: Vec<String>,
}

/// The compiled unit: name + template IR + contracts sidecar
/// (`raxor.workflow-ir.v1`). `TemplateDefinition` itself carries neither a
/// name nor contracts today (RSI-PLAN §1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompiledWorkflow {
    pub schema_version: String,
    pub name: String,
    pub definition: TemplateDefinition,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contracts: Vec<TransitionContract>,
    /// transition key -> (line, col) of its step/transition in the source,
    /// for editor-diagram sync (RSI-PLAN §4). Empty for decompiled/SDK IR;
    /// not serialised into the IR JSON contract.
    #[serde(skip)]
    pub source_spans: Vec<(String, usize, usize)>,
}

impl CompiledWorkflow {
    pub fn to_ir_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
    pub fn from_ir_json(v: &Value) -> Result<Self, String> {
        let cw: CompiledWorkflow =
            serde_json::from_value(v.clone()).map_err(|e| format!("invalid workflow IR: {e}"))?;
        if cw.schema_version != IR_SCHEMA_VERSION {
            return Err(format!(
                "schema_version must be {IR_SCHEMA_VERSION}, got {}",
                cw.schema_version
            ));
        }
        Ok(cw)
    }
}

// ---------- lexer ----------

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Str(String),
    Num(Value),
    Sym(&'static str),
    Eof,
}
#[derive(Debug, Clone)]
struct Token {
    tok: Tok,
    line: usize,
    col: usize,
}
impl Token {
    fn describe(&self) -> String {
        match &self.tok {
            Tok::Ident(s) => format!("'{s}'"),
            Tok::Str(s) => format!("string {s:?}"),
            Tok::Num(n) => format!("number {n}"),
            Tok::Sym(s) => format!("'{s}'"),
            Tok::Eof => "end of input".into(),
        }
    }
}

fn lex(src: &str) -> Result<Vec<Token>, DslError> {
    let bytes: Vec<char> = src.chars().collect();
    let mut toks = Vec::new();
    let (mut i, mut line, mut col) = (0usize, 1usize, 1usize);
    let err = |line, col, message: String| DslError { message, line, col };
    while i < bytes.len() {
        let c = bytes[i];
        let (l, cc) = (line, col);
        let adv = |n: usize, i: &mut usize, line: &mut usize, col: &mut usize| {
            for _ in 0..n {
                if bytes[*i] == '\n' {
                    *line += 1;
                    *col = 1;
                } else {
                    *col += 1;
                }
                *i += 1;
            }
        };
        match c {
            c if c.is_whitespace() => adv(1, &mut i, &mut line, &mut col),
            '/' if bytes.get(i + 1) == Some(&'/') => {
                while i < bytes.len() && bytes[i] != '\n' {
                    adv(1, &mut i, &mut line, &mut col);
                }
            }
            '"' => {
                let start = i;
                adv(1, &mut i, &mut line, &mut col);
                let mut closed = false;
                while i < bytes.len() {
                    match bytes[i] {
                        '\\' => adv(2.min(bytes.len() - i), &mut i, &mut line, &mut col),
                        '"' => {
                            adv(1, &mut i, &mut line, &mut col);
                            closed = true;
                            break;
                        }
                        '\n' => break,
                        _ => adv(1, &mut i, &mut line, &mut col),
                    }
                }
                if !closed {
                    return Err(err(l, cc, "unterminated string".into()));
                }
                let raw: String = bytes[start..i].iter().collect();
                let s: String = serde_json::from_str(&raw)
                    .map_err(|e| err(l, cc, format!("invalid string literal: {e}")))?;
                toks.push(Token {
                    tok: Tok::Str(s),
                    line: l,
                    col: cc,
                });
            }
            c if c.is_ascii_digit()
                || (c == '-' && bytes.get(i + 1).is_some_and(|d| d.is_ascii_digit())) =>
            {
                let start = i;
                if c == '-' {
                    adv(1, &mut i, &mut line, &mut col);
                }
                while i < bytes.len()
                    && (bytes[i].is_ascii_digit()
                        || matches!(bytes[i], '.' | 'e' | 'E' | '+' | '-'))
                {
                    // Stop '.' from swallowing a following path segment:
                    // only consume '.' when a digit follows.
                    if bytes[i] == '.' && !bytes.get(i + 1).is_some_and(|d| d.is_ascii_digit()) {
                        break;
                    }
                    if matches!(bytes[i], '+' | '-') && !matches!(bytes[i - 1], 'e' | 'E') {
                        break;
                    }
                    adv(1, &mut i, &mut line, &mut col);
                }
                let raw: String = bytes[start..i].iter().collect();
                let n: Value = serde_json::from_str(&raw)
                    .map_err(|_| err(l, cc, format!("invalid number '{raw}'")))?;
                toks.push(Token {
                    tok: Tok::Num(n),
                    line: l,
                    col: cc,
                });
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                let start = i;
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], '_' | '-'))
                {
                    adv(1, &mut i, &mut line, &mut col);
                }
                // A trailing '-' belongs to an arrow, not the ident.
                while i > start && bytes[i - 1] == '-' {
                    i -= 1;
                    col -= 1;
                }
                let s: String = bytes[start..i].iter().collect();
                toks.push(Token {
                    tok: Tok::Ident(s),
                    line: l,
                    col: cc,
                });
            }
            _ => {
                let rest: String = bytes[i..].iter().take(7).collect();
                let syms: &[&str] = &[
                    "-read->", "==", "!=", "&&", "||", "=>", "->", "<-", "{", "}", "(", ")", "[",
                    "]", ";", ",", ":", "=", ">", "<", "!", "@", ".",
                ];
                match syms.iter().find(|s| rest.starts_with(**s)) {
                    Some(s) => {
                        toks.push(Token {
                            tok: Tok::Sym(s),
                            line: l,
                            col: cc,
                        });
                        adv(s.len(), &mut i, &mut line, &mut col);
                    }
                    None => return Err(err(l, cc, format!("unexpected character '{c}'"))),
                }
            }
        }
    }
    toks.push(Token {
        tok: Tok::Eof,
        line,
        col,
    });
    Ok(toks)
}

// ---------- AST ----------

#[derive(Debug, Clone)]
enum Leaf {
    Handler {
        key: String,
        version: u32,
        args: Value,
    },
    AgentTask {
        args: Value,
    },
    SubWorkflow {
        name: String,
        args: Value,
    },
}

#[derive(Debug, Clone, Default)]
struct Step {
    key: String,
    line: usize,
    col: usize,
    leaf: Option<Leaf>,
    label: Option<String>,
    requires: Option<ContractExpr>,
    ensures: Option<ContractExpr>,
    effects: Vec<String>,
    guard: Option<ContractExpr>,
    join: Option<JoinPolicyV1>,
    retry: Option<RetrySpec>,
    timeout_ms: Option<u64>,
    delay_ms: Option<u64>,
    error_place: Option<String>,
    mappings: Vec<Mapping>,
    pin: Option<HandlerPin>,
}

#[derive(Debug, Clone)]
enum Node {
    Seq(Vec<Node>),
    Parallel {
        join: JoinPolicyV1,
        branches: Vec<Node>,
    },
    Choice(Vec<(Option<ContractExpr>, Node)>),
    Step(Box<Step>),
}

#[derive(Debug, Clone)]
enum NetItem {
    Place(TemplatePlace, usize, usize),
    Transition(Box<Step>),
    Arc(TemplateArc, usize, usize),
}

#[derive(Debug, Clone)]
struct WorkflowAst {
    name: String,
    params: Vec<ParamSpec>,
    bounds: TemplateBounds,
    body: Option<Node>,
    net: Option<Vec<NetItem>>,
}

// ---------- parser (recursive descent) ----------

struct Parser {
    toks: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> &Token {
        &self.toks[self.pos.min(self.toks.len() - 1)]
    }
    fn next(&mut self) -> Token {
        let t = self.peek().clone();
        if self.pos < self.toks.len() - 1 {
            self.pos += 1;
        }
        t
    }
    fn err(&self, message: impl Into<String>) -> DslError {
        let t = self.peek();
        DslError {
            message: message.into(),
            line: t.line,
            col: t.col,
        }
    }
    fn err_at(&self, line: usize, col: usize, message: impl Into<String>) -> DslError {
        DslError {
            message: message.into(),
            line,
            col,
        }
    }
    fn is_sym(&self, s: &str) -> bool {
        matches!(&self.peek().tok, Tok::Sym(x) if *x == s)
    }
    fn is_kw(&self, s: &str) -> bool {
        matches!(&self.peek().tok, Tok::Ident(x) if x == s)
    }
    fn eat_sym(&mut self, s: &str) -> bool {
        if self.is_sym(s) {
            self.next();
            true
        } else {
            false
        }
    }
    fn eat_kw(&mut self, s: &str) -> bool {
        if self.is_kw(s) {
            self.next();
            true
        } else {
            false
        }
    }
    fn expect_sym(&mut self, s: &str) -> Result<(), DslError> {
        if self.eat_sym(s) {
            Ok(())
        } else {
            Err(self.err(format!("expected '{s}', found {}", self.peek().describe())))
        }
    }
    fn expect_kw(&mut self, s: &str) -> Result<Token, DslError> {
        if self.is_kw(s) {
            Ok(self.next())
        } else {
            Err(self.err(format!("expected '{s}', found {}", self.peek().describe())))
        }
    }
    fn ident(&mut self) -> Result<(String, Token), DslError> {
        match self.peek().tok.clone() {
            Tok::Ident(s) => Ok((s, self.next())),
            _ => Err(self.err(format!(
                "expected identifier, found {}",
                self.peek().describe()
            ))),
        }
    }
    fn string(&mut self) -> Result<String, DslError> {
        match self.peek().tok.clone() {
            Tok::Str(s) => {
                self.next();
                Ok(s)
            }
            _ => Err(self.err(format!("expected string, found {}", self.peek().describe()))),
        }
    }
    fn uint(&mut self) -> Result<u64, DslError> {
        match self.peek().tok.clone() {
            Tok::Num(n) => match n.as_u64() {
                Some(v) => {
                    self.next();
                    Ok(v)
                }
                None => Err(self.err(format!("expected non-negative integer, found {n}"))),
            },
            _ => Err(self.err(format!(
                "expected non-negative integer, found {}",
                self.peek().describe()
            ))),
        }
    }
    /// Dotted name: handler keys, effect atoms (fs.read), paths.
    fn dotted(&mut self) -> Result<Vec<String>, DslError> {
        let mut parts = vec![self.ident()?.0];
        while self.is_sym(".") {
            self.next();
            parts.push(self.ident()?.0);
        }
        Ok(parts)
    }

    fn parse_workflow(&mut self) -> Result<WorkflowAst, DslError> {
        self.expect_kw("workflow")?;
        let (name, _) = self.ident()?;
        self.expect_sym("{")?;
        let mut ast = WorkflowAst {
            name,
            params: Vec::new(),
            bounds: TemplateBounds::default(),
            body: None,
            net: None,
        };
        loop {
            if self.eat_sym("}") {
                break;
            }
            if matches!(self.peek().tok, Tok::Eof) {
                return Err(self.err("expected '}' to close workflow, found end of input"));
            }
            if self.is_kw("param") {
                let p = self.parse_param()?;
                if ast.params.iter().any(|q| q.name == p.name) {
                    return Err(self.err(format!("duplicate param '{}'", p.name)));
                }
                ast.params.push(p);
            } else if self.is_kw("bounds") {
                ast.bounds = self.parse_bounds()?;
            } else if self.is_kw("net") {
                if ast.body.is_some() || ast.net.is_some() {
                    return Err(self.err("workflow has more than one body (net/composition)"));
                }
                ast.net = Some(self.parse_net()?);
            } else {
                if ast.body.is_some() || ast.net.is_some() {
                    return Err(self.err("workflow has more than one body (net/composition)"));
                }
                ast.body = Some(self.parse_node()?);
                self.eat_sym(";");
            }
        }
        if !matches!(self.peek().tok, Tok::Eof) {
            return Err(self.err(format!(
                "unexpected {} after workflow definition",
                self.peek().describe()
            )));
        }
        if ast.body.is_none() && ast.net.is_none() {
            return Err(
                self.err("workflow has no body: expected seq/parallel/choice/step or net { … }")
            );
        }
        Ok(ast)
    }

    fn parse_param(&mut self) -> Result<ParamSpec, DslError> {
        self.expect_kw("param")?;
        let (name, ntok) = self.ident()?;
        self.expect_sym(":")?;
        let (ty, ttok) = self.ident()?;
        let param_type = match ty.as_str() {
            "string" => ParamType::String,
            "number" => ParamType::Number,
            "integer" => ParamType::Integer,
            "boolean" => ParamType::Boolean,
            "object" => ParamType::Object,
            "array" => ParamType::Array,
            "secret_ref" => ParamType::SecretRef,
            other => {
                return Err(self.err_at(
                    ttok.line,
                    ttok.col,
                    format!("unknown param type '{other}' (string|number|integer|boolean|object|array|secret_ref)"),
                ))
            }
        };
        let required = self.eat_kw("required");
        let mut default = None;
        if self.eat_sym("=") {
            default = Some(self.parse_value()?);
        }
        let description = match self.peek().tok.clone() {
            Tok::Str(_) => Some(self.string()?),
            _ => None,
        };
        self.expect_sym(";")?;
        if required && default.is_some() {
            return Err(self.err_at(
                ntok.line,
                ntok.col,
                format!("param '{name}' is both required and has a default"),
            ));
        }
        if let Some(d) = &default {
            let ok = match param_type {
                ParamType::String => d.is_string(),
                ParamType::Number => d.is_number(),
                ParamType::Integer => d.as_i64().is_some() || d.as_u64().is_some(),
                ParamType::Boolean => d.is_boolean(),
                ParamType::Object => d.is_object(),
                ParamType::Array => d.is_array(),
                ParamType::SecretRef => d.get("secret_ref").is_some(),
            };
            if !ok {
                return Err(self.err_at(
                    ntok.line,
                    ntok.col,
                    format!("param '{name}' default {d} does not match type {ty}"),
                ));
            }
        }
        Ok(ParamSpec {
            name,
            param_type,
            required,
            default,
            description,
        })
    }

    fn parse_bounds(&mut self) -> Result<TemplateBounds, DslError> {
        self.expect_kw("bounds")?;
        let mut b = TemplateBounds::default();
        while !self.is_sym(";") {
            let (k, ktok) = self.ident()?;
            self.expect_sym("=")?;
            let v = self.uint()? as u32;
            match k.as_str() {
                "max_tokens" => b.max_tokens = v,
                "max_dynamic_nodes" => b.max_dynamic_nodes = v,
                "max_depth" => b.max_depth = v,
                other => {
                    return Err(self.err_at(
                        ktok.line,
                        ktok.col,
                        format!(
                            "unknown bounds key '{other}' (max_tokens|max_dynamic_nodes|max_depth)"
                        ),
                    ))
                }
            }
        }
        self.expect_sym(";")?;
        Ok(b)
    }

    fn parse_node(&mut self) -> Result<Node, DslError> {
        if self.eat_kw("seq") {
            self.expect_sym("{")?;
            let mut nodes = Vec::new();
            loop {
                if self.eat_sym("}") {
                    break;
                }
                nodes.push(self.parse_node()?);
                self.eat_sym(";");
            }
            if nodes.is_empty() {
                return Err(self.err("seq { } must contain at least one step"));
            }
            Ok(Node::Seq(nodes))
        } else if self.eat_kw("parallel") {
            let join = if self.eat_kw("join") {
                self.parse_join()?
            } else {
                JoinPolicyV1::default()
            };
            self.expect_sym("{")?;
            let mut branches = Vec::new();
            loop {
                if self.eat_sym("}") {
                    break;
                }
                branches.push(self.parse_node()?);
                self.eat_sym(";");
            }
            if branches.len() < 2 {
                return Err(self.err("parallel { } needs at least two branches"));
            }
            Ok(Node::Parallel { join, branches })
        } else if self.eat_kw("choice") {
            self.expect_sym("{")?;
            let mut branches: Vec<(Option<ContractExpr>, Node)> = Vec::new();
            loop {
                if self.eat_sym("}") {
                    break;
                }
                let cond = if self.eat_kw("when") {
                    Some(self.parse_expr()?)
                } else if self.eat_kw("else") {
                    if branches.iter().any(|(c, _)| c.is_none()) {
                        return Err(self.err("choice has more than one else branch"));
                    }
                    None
                } else {
                    return Err(self.err(format!(
                        "expected 'when' or 'else' in choice, found {}",
                        self.peek().describe()
                    )));
                };
                self.expect_sym("=>")?;
                let node = self.parse_node()?;
                branches.push((cond, node));
                self.eat_sym(";");
            }
            if branches.len() < 2 {
                return Err(self.err("choice { } needs at least two branches"));
            }
            if branches[..branches.len() - 1]
                .iter()
                .any(|(c, _)| c.is_none())
            {
                return Err(self.err("else branch must be last in choice"));
            }
            Ok(Node::Choice(branches))
        } else if self.is_kw("step") {
            Ok(Node::Step(Box::new(self.parse_step()?)))
        } else {
            Err(self.err(format!(
                "expected seq/parallel/choice/step, found {}",
                self.peek().describe()
            )))
        }
    }

    fn parse_step(&mut self) -> Result<Step, DslError> {
        let stok = self.expect_kw("step")?;
        let (key, _) = self.ident()?;
        self.expect_sym("=")?;
        let leaf = self.parse_leaf()?;
        let mut step = Step {
            key,
            line: stok.line,
            col: stok.col,
            leaf: Some(leaf),
            ..Default::default()
        };
        self.parse_clauses(&mut step)?;
        self.expect_sym(";")?;
        Ok(step)
    }

    fn parse_leaf(&mut self) -> Result<Leaf, DslError> {
        if self.eat_kw("handler") {
            let key = self.dotted()?.join(".");
            let version = if self.eat_sym("@") {
                self.uint()? as u32
            } else {
                1
            };
            let args = if self.is_sym("(") {
                self.parse_args()?
            } else {
                json!({})
            };
            Ok(Leaf::Handler { key, version, args })
        } else if self.eat_kw("agent_task") {
            let args = if self.is_sym("(") {
                self.parse_args()?
            } else {
                json!({})
            };
            Ok(Leaf::AgentTask { args })
        } else if self.eat_kw("subworkflow") {
            let (name, _) = self.ident()?;
            let args = if self.is_sym("(") {
                self.parse_args()?
            } else {
                json!({})
            };
            Ok(Leaf::SubWorkflow { name, args })
        } else {
            Err(self.err(format!(
                "expected handler/agent_task/subworkflow, found {}",
                self.peek().describe()
            )))
        }
    }

    fn parse_args(&mut self) -> Result<Value, DslError> {
        self.expect_sym("(")?;
        let mut map = Map::new();
        if self.eat_sym(")") {
            return Ok(Value::Object(map));
        }
        loop {
            let (k, _) = self.ident()?;
            self.expect_sym("=")?;
            let v = self.parse_value()?;
            if map.insert(k.clone(), v).is_some() {
                return Err(self.err(format!("duplicate argument '{k}'")));
            }
            if self.eat_sym(")") {
                break;
            }
            self.expect_sym(",")?;
        }
        Ok(Value::Object(map))
    }

    fn parse_value(&mut self) -> Result<Value, DslError> {
        match self.peek().tok.clone() {
            Tok::Str(s) => {
                self.next();
                Ok(Value::String(s))
            }
            Tok::Num(n) => {
                self.next();
                Ok(n)
            }
            Tok::Sym("[") => {
                self.next();
                let mut items = Vec::new();
                if self.eat_sym("]") {
                    return Ok(Value::Array(items));
                }
                loop {
                    items.push(self.parse_value()?);
                    if self.eat_sym("]") {
                        break;
                    }
                    self.expect_sym(",")?;
                }
                Ok(Value::Array(items))
            }
            Tok::Sym("{") => {
                self.next();
                let mut map = Map::new();
                if self.eat_sym("}") {
                    return Ok(Value::Object(map));
                }
                loop {
                    let k = match self.peek().tok.clone() {
                        Tok::Str(_) => self.string()?,
                        _ => self.ident()?.0,
                    };
                    self.expect_sym(":")?;
                    let v = self.parse_value()?;
                    map.insert(k, v);
                    if self.eat_sym("}") {
                        break;
                    }
                    self.expect_sym(",")?;
                }
                Ok(Value::Object(map))
            }
            Tok::Ident(id) if id == "true" || id == "false" || id == "null" => {
                self.next();
                Ok(match id.as_str() {
                    "true" => json!(true),
                    "false" => json!(false),
                    _ => Value::Null,
                })
            }
            Tok::Ident(id) if id == "params" => {
                // params.x -> {"$param": "x"} placeholder (RSI-PLAN §2.3).
                self.next();
                self.expect_sym(".")?;
                let (name, _) = self.ident()?;
                Ok(json!({ "$param": name }))
            }
            _ => Err(self.err(format!(
                "expected value (string/number/true/false/null/[/{{/params.x), found {}",
                self.peek().describe()
            ))),
        }
    }

    fn parse_join(&mut self) -> Result<JoinPolicyV1, DslError> {
        let (kind, ktok) = self.ident()?;
        // Optional flags in any order: cancel, emit_partial, emit_empty.
        let mut cancel = false;
        let mut emit_partial = false;
        let mut emit_empty = false;
        let mut min_count = 0u32;
        let mut deadline_ms = None;
        match kind.as_str() {
            "quorum" => min_count = self.uint()? as u32,
            "best_effort" => {
                if matches!(self.peek().tok, Tok::Num(_)) {
                    deadline_ms = Some(self.uint()?);
                }
            }
            "all" | "any" => {}
            other => {
                return Err(self.err_at(
                    ktok.line,
                    ktok.col,
                    format!("unknown join policy '{other}' (all|any|quorum N|best_effort [ms])"),
                ))
            }
        }
        loop {
            if self.eat_kw("cancel") {
                cancel = true;
            } else if self.eat_kw("emit_partial") {
                emit_partial = true;
            } else if self.eat_kw("emit_empty") {
                emit_empty = true;
            } else {
                break;
            }
        }
        Ok(match kind.as_str() {
            "all" => JoinPolicyV1::All {
                on_failure: if emit_partial {
                    OnFailure::EmitPartial
                } else {
                    OnFailure::Fail
                },
            },
            "any" => JoinPolicyV1::Any {
                cancel_remaining: cancel,
                on_all_failed: if emit_empty {
                    OnAllFailed::EmitEmpty
                } else {
                    OnAllFailed::Fail
                },
            },
            "quorum" => JoinPolicyV1::Quorum {
                min_count,
                cancel_remaining: cancel,
                on_quorum_unreachable: if emit_partial {
                    OnQuorumUnreachable::EmitPartial
                } else {
                    OnQuorumUnreachable::Fail
                },
            },
            _ => JoinPolicyV1::BestEffort {
                deadline_ms,
                cancel_remaining: cancel,
                on_all_failed: if emit_empty {
                    OnAllFailed::EmitEmpty
                } else {
                    OnAllFailed::Fail
                },
                on_deadline_no_success: if emit_empty {
                    OnAllFailed::EmitEmpty
                } else {
                    OnAllFailed::Fail
                },
            },
        })
    }

    fn parse_clauses(&mut self, step: &mut Step) -> Result<(), DslError> {
        loop {
            if self.eat_kw("label") {
                step.label = Some(self.string()?);
            } else if self.is_kw("requires") {
                let t = self.next();
                let e = self.parse_expr()?;
                check_roots(&e, &["params", "tokens"], "requires", t.line, t.col)?;
                step.requires = Some(e);
            } else if self.is_kw("ensures") {
                let t = self.next();
                let e = self.parse_expr()?;
                check_roots(&e, &["output", "params"], "ensures", t.line, t.col)?;
                step.ensures = Some(e);
            } else if self.eat_kw("effects") {
                self.expect_sym("[")?;
                if !self.eat_sym("]") {
                    loop {
                        let parts = self.dotted()?;
                        let atom = parts.join(".");
                        if !EFFECT_ATOMS.contains(&atom.as_str()) {
                            return Err(self.err(format!(
                                "unknown effect atom '{atom}' (one of {})",
                                EFFECT_ATOMS.join(", ")
                            )));
                        }
                        step.effects.push(atom);
                        if self.eat_sym("]") {
                            break;
                        }
                        self.expect_sym(",")?;
                    }
                }
            } else if self.is_kw("guard") {
                let t = self.next();
                let e = self.parse_expr()?;
                check_roots(&e, &["params", "tokens"], "guard", t.line, t.col)?;
                step.guard = Some(e);
            } else if self.eat_kw("join") {
                step.join = Some(self.parse_join()?);
            } else if self.eat_kw("retry") {
                let max_attempts = self.uint()? as u32;
                let backoff_ms = if self.eat_kw("backoff") {
                    self.uint()?
                } else {
                    0
                };
                step.retry = Some(RetrySpec {
                    max_attempts,
                    backoff_ms,
                });
            } else if self.eat_kw("timeout") {
                step.timeout_ms = Some(self.uint()?);
            } else if self.eat_kw("delay") {
                step.delay_ms = Some(self.uint()?);
            } else if self.eat_kw("on_error") {
                step.error_place = Some(self.ident()?.0);
            } else if self.eat_kw("map") {
                let to = self.string()?;
                self.expect_sym("<-")?;
                // `map "/to" <- "/from/pointer"` copies a field;
                // `map "/to" <- literal <value>` sets a literal.
                // The `literal` keyword (emitted by the decompiler,
                // Wave 2) disambiguates string literals from
                // pointers; a bare string that cannot be an RFC
                // 6901 pointer (not "" and not starting with "/")
                // is also read as a literal, so pre-Wave-2
                // decompiled text like `map "/kind" <- "demo"`
                // round-trips instead of failing validation.
                let mapping = if self.eat_kw("literal") {
                    Mapping {
                        to,
                        from: None,
                        literal: Some(self.parse_value()?),
                    }
                } else {
                    match self.peek().tok.clone() {
                        Tok::Str(s) if s.is_empty() || s.starts_with('/') => Mapping {
                            to,
                            from: Some(self.string()?),
                            literal: None,
                        },
                        Tok::Str(_) => Mapping {
                            to,
                            from: None,
                            literal: Some(Value::String(self.string()?)),
                        },
                        _ => Mapping {
                            to,
                            from: None,
                            literal: Some(self.parse_value()?),
                        },
                    }
                };
                step.mappings.push(mapping);
            } else if self.eat_kw("pin") {
                let mut pin = HandlerPin {
                    registry_id: String::new(),
                    version: String::new(),
                    commit_sha: String::new(),
                    source_hash: String::new(),
                };
                // pin registry="…" version="…" commit="…" source_hash="…"
                for _ in 0..4 {
                    let (k, ktok) = self.ident()?;
                    self.expect_sym("=")?;
                    let v = self.string()?;
                    match k.as_str() {
                        "registry" => pin.registry_id = v,
                        "version" => pin.version = v,
                        "commit" => pin.commit_sha = v,
                        "source_hash" => pin.source_hash = v,
                        other => {
                            return Err(self.err_at(
                                ktok.line,
                                ktok.col,
                                format!(
                                "unknown pin field '{other}' (registry|version|commit|source_hash)"
                            ),
                            ))
                        }
                    }
                }
                step.pin = Some(pin);
            } else {
                break;
            }
        }
        Ok(())
    }

    fn parse_net(&mut self) -> Result<Vec<NetItem>, DslError> {
        self.expect_kw("net")?;
        self.expect_sym("{")?;
        let mut items = Vec::new();
        loop {
            if self.eat_sym("}") {
                break;
            }
            if self.is_kw("place") {
                let ptok = self.next();
                let (key, _) = self.ident()?;
                let mut place = TemplatePlace {
                    key,
                    label: None,
                    is_start: false,
                    is_end: false,
                    color_set: None,
                };
                loop {
                    if self.eat_kw("start") {
                        place.is_start = true;
                    } else if self.eat_kw("end") {
                        place.is_end = true;
                    } else if self.eat_kw("color") {
                        place.color_set = Some(self.ident()?.0);
                    } else if self.eat_kw("label") {
                        place.label = Some(self.string()?);
                    } else {
                        break;
                    }
                }
                self.expect_sym(";")?;
                items.push(NetItem::Place(place, ptok.line, ptok.col));
            } else if self.is_kw("transition") {
                let ttok = self.next();
                let (key, _) = self.ident()?;
                self.expect_sym("=")?;
                let leaf = self.parse_leaf()?;
                let mut step = Step {
                    key,
                    line: ttok.line,
                    col: ttok.col,
                    leaf: Some(leaf),
                    ..Default::default()
                };
                self.parse_clauses(&mut step)?;
                self.expect_sym(";")?;
                items.push(NetItem::Transition(Box::new(step)));
            } else if self.is_kw("arc") {
                let atok = self.next();
                let (from, _) = self.ident()?;
                let read = if self.eat_sym("-read->") {
                    true
                } else {
                    self.expect_sym("->")?;
                    false
                };
                let (to, _) = self.ident()?;
                self.expect_sym(";")?;
                items.push(NetItem::Arc(
                    TemplateArc { from, to, read },
                    atok.line,
                    atok.col,
                ));
            } else {
                return Err(self.err(format!(
                    "expected place/transition/arc in net, found {}",
                    self.peek().describe()
                )));
            }
        }
        if items.is_empty() {
            return Err(self.err("net { } must declare places/transitions/arcs"));
        }
        Ok(items)
    }

    // expr := or; or := and ("||" and)*; and := unary ("&&" unary)*
    fn parse_expr(&mut self) -> Result<ContractExpr, DslError> {
        let mut args = vec![self.parse_and()?];
        while self.eat_sym("||") {
            args.push(self.parse_and()?);
        }
        Ok(if args.len() == 1 {
            args.pop().unwrap()
        } else {
            ContractExpr::AnyOf { args }
        })
    }
    fn parse_and(&mut self) -> Result<ContractExpr, DslError> {
        let mut args = vec![self.parse_unary()?];
        while self.eat_sym("&&") {
            args.push(self.parse_unary()?);
        }
        Ok(if args.len() == 1 {
            args.pop().unwrap()
        } else {
            ContractExpr::AllOf { args }
        })
    }
    fn parse_unary(&mut self) -> Result<ContractExpr, DslError> {
        if self.eat_sym("!") {
            return Ok(ContractExpr::Not {
                arg: Box::new(self.parse_unary()?),
            });
        }
        if self.eat_sym("(") {
            let e = self.parse_expr()?;
            self.expect_sym(")")?;
            return Ok(e);
        }
        if self.eat_kw("exists") {
            self.expect_sym("(")?;
            let path = self.parse_path()?;
            self.expect_sym(")")?;
            return Ok(ContractExpr::Exists { path });
        }
        let path = self.parse_path()?;
        if self.eat_sym("==") {
            Ok(ContractExpr::Eq {
                path,
                value: self.parse_scalar()?,
            })
        } else if self.eat_sym("!=") {
            Ok(ContractExpr::Neq {
                path,
                value: self.parse_scalar()?,
            })
        } else if self.eat_sym(">") {
            Ok(ContractExpr::Gt {
                path,
                value: self.parse_number()?,
            })
        } else if self.eat_sym("<") {
            Ok(ContractExpr::Lt {
                path,
                value: self.parse_number()?,
            })
        } else if self.eat_kw("in") {
            self.expect_sym("[")?;
            let mut values = Vec::new();
            if !self.eat_sym("]") {
                loop {
                    values.push(self.parse_scalar()?);
                    if self.eat_sym("]") {
                        break;
                    }
                    self.expect_sym(",")?;
                }
            }
            Ok(ContractExpr::In { path, values })
        } else {
            // Bare path = existence.
            Ok(ContractExpr::Exists { path })
        }
    }
    fn parse_path(&mut self) -> Result<String, DslError> {
        let parts = self.dotted()?;
        if parts.len() < 2 && !matches!(parts[0].as_str(), "params" | "output") {
            return Err(self.err(format!(
                "path '{}' needs a root: params.x, tokens.<place>.x, or output.x",
                parts[0]
            )));
        }
        Ok(format!("/{}", parts.join("/")))
    }
    fn parse_scalar(&mut self) -> Result<Value, DslError> {
        match self.peek().tok.clone() {
            Tok::Str(_) | Tok::Num(_) => self.parse_value(),
            Tok::Ident(id) if id == "true" || id == "false" || id == "null" => self.parse_value(),
            _ => Err(self.err(format!(
                "expected literal (string/number/true/false/null), found {}",
                self.peek().describe()
            ))),
        }
    }
    fn parse_number(&mut self) -> Result<f64, DslError> {
        match self.peek().tok.clone() {
            Tok::Num(n) => {
                self.next();
                n.as_f64()
                    .ok_or_else(|| self.err(format!("invalid number {n}")))
            }
            _ => Err(self.err(format!("expected number, found {}", self.peek().describe()))),
        }
    }
}

fn check_roots(
    e: &ContractExpr,
    allowed: &[&str],
    clause: &str,
    line: usize,
    col: usize,
) -> Result<(), DslError> {
    let mut paths = Vec::new();
    e.paths(&mut paths);
    for p in paths {
        let root = p.trim_start_matches('/').split('/').next().unwrap_or("");
        if !allowed.contains(&root) {
            return Err(DslError {
                message: format!(
                    "{clause} path '{p}' has root '{root}'; allowed roots: {}",
                    allowed.join(", ")
                ),
                line,
                col,
            });
        }
    }
    Ok(())
}

// ---------- compiler: AST -> TemplateDefinition + contracts ----------

fn conjoin(guards: Vec<Guard>) -> Guard {
    let mut flat: Vec<Guard> = Vec::new();
    for g in guards {
        match g {
            Guard::Always => {}
            Guard::AllOf { args } => flat.extend(args),
            other => flat.push(other),
        }
    }
    match flat.len() {
        0 => Guard::Always,
        1 => flat.pop().unwrap(),
        _ => Guard::AllOf { args: flat },
    }
}

fn step_transition(
    step: &Step,
    extra_guard: Option<Guard>,
) -> (TemplateTransition, TransitionContract) {
    let (handler_key, version, args) = match step.leaf.as_ref().expect("leaf set by parser") {
        Leaf::Handler { key, version, args } => (key.clone(), *version, args.clone()),
        Leaf::AgentTask { args } => (AGENT_TASK_HANDLER.into(), 1, args.clone()),
        Leaf::SubWorkflow { name, args } => {
            let mut map = match args {
                Value::Object(m) => m.clone(),
                _ => Map::new(),
            };
            map.insert("workflow".into(), Value::String(name.clone()));
            (SUBWORKFLOW_HANDLER.into(), 1, Value::Object(map))
        }
    };
    // requires projects to the runtime guard when guard-expressible
    // (RSI-PLAN §3.2); the contract sidecar keeps the original.
    let mut guards = Vec::new();
    if let Some(g) = extra_guard {
        guards.push(g);
    }
    if let Some(g) = &step.guard {
        if let Some(g) = g.to_guard() {
            guards.push(g);
        }
    }
    if let Some(r) = &step.requires {
        if let Some(g) = r.to_guard() {
            guards.push(g);
        }
    }
    let transition = TemplateTransition {
        key: step.key.clone(),
        label: step.label.clone(),
        handler_key,
        handler_schema_version: version,
        args,
        guard: conjoin(guards),
        join: step.join.clone().unwrap_or_default(),
        retry: step.retry.clone().unwrap_or_default(),
        output_mappings: step.mappings.clone(),
        error_place: step.error_place.clone(),
        delay_ms: step.delay_ms,
        timeout_ms: step.timeout_ms,
        resources: None,
        handler_pin: step.pin.clone(),
    };
    let contract = TransitionContract {
        transition: step.key.clone(),
        requires: step.requires.clone(),
        ensures: step.ensures.clone(),
        effects: step.effects.clone(),
    };
    (transition, contract)
}

struct Compiler {
    places: Vec<TemplatePlace>,
    transitions: Vec<TemplateTransition>,
    arcs: Vec<(TemplateArc, usize, usize)>,
    contracts: Vec<TransitionContract>,
    spans: Vec<(String, usize, usize)>,
    step_keys: HashSet<String>,
    counter: usize,
}

impl Compiler {
    fn new() -> Self {
        Compiler {
            places: Vec::new(),
            transitions: Vec::new(),
            arcs: Vec::new(),
            contracts: Vec::new(),
            spans: Vec::new(),
            step_keys: HashSet::new(),
            counter: 0,
        }
    }
    fn place(&mut self, key: &str, is_start: bool, is_end: bool) {
        if let Some(p) = self.places.iter_mut().find(|p| p.key == key) {
            p.is_start |= is_start;
            p.is_end |= is_end;
        } else {
            self.places.push(TemplatePlace {
                key: key.into(),
                label: None,
                is_start,
                is_end,
                color_set: None,
            });
        }
    }
    fn arc(&mut self, from: &str, to: &str) {
        self.arcs.push((
            TemplateArc {
                from: from.into(),
                to: to.into(),
                read: false,
            },
            0,
            0,
        ));
    }
    fn add_transition(&mut self, t: TemplateTransition, c: TransitionContract) {
        if c.requires.is_some() || c.ensures.is_some() || !c.effects.is_empty() {
            self.contracts.push(c);
        }
        self.transitions.push(t);
    }
    fn generated(&mut self, kind: &str, handler: &str, join: JoinPolicyV1) -> String {
        self.counter += 1;
        let key = format!("__{kind}_{}", self.counter);
        self.transitions.push(TemplateTransition {
            key: key.clone(),
            label: Some(format!("{kind} (generated)")),
            handler_key: handler.into(),
            handler_schema_version: 1,
            args: json!({}),
            guard: Guard::Always,
            join,
            retry: RetrySpec::default(),
            output_mappings: Vec::new(),
            error_place: None,
            delay_ms: None,
            timeout_ms: None,
            resources: None,
            handler_pin: None,
        });
        key
    }

    /// Compile `node` consuming `entry`, producing into `exit` when given
    /// (choice/parallel merge), else a fresh `after_<step>` place.
    /// Returns the exit place key.
    fn node(
        &mut self,
        node: &Node,
        entry: &str,
        exit: Option<&str>,
        extra_guard: Option<Guard>,
    ) -> Result<String, DslError> {
        match node {
            Node::Step(step) => {
                if !self.step_keys.insert(step.key.clone()) {
                    return Err(DslError {
                        message: format!("duplicate step key '{}'", step.key),
                        line: step.line,
                        col: step.col,
                    });
                }
                let out = exit
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| format!("after_{}", step.key));
                self.place(&out, false, false);
                let (t, c) = step_transition(step, extra_guard);
                self.spans.push((step.key.clone(), step.line, step.col));
                self.arc(entry, &step.key);
                self.arc(&step.key, &out);
                if let Some(ep) = &step.error_place {
                    self.place(ep, false, false);
                }
                self.add_transition(t, c);
                Ok(out)
            }
            Node::Seq(nodes) => {
                let mut cur = entry.to_string();
                for (i, n) in nodes.iter().enumerate() {
                    let last = i + 1 == nodes.len();
                    cur = self.node(
                        n,
                        &cur.clone(),
                        if last { exit } else { None },
                        if i == 0 { extra_guard.clone() } else { None },
                    )?;
                }
                Ok(cur)
            }
            Node::Parallel { join, branches } => {
                let out = exit.map(|s| s.to_string()).unwrap_or_else(|| {
                    self.counter += 1;
                    format!("after_parallel_{}", self.counter)
                });
                self.place(&out, false, false);
                let fork = self.generated("fork", "builtin.map", JoinPolicyV1::default());
                if let Some(g) = extra_guard {
                    if let Some(t) = self.transitions.iter_mut().find(|t| t.key == fork) {
                        t.guard = conjoin(vec![t.guard.clone(), g]);
                    }
                }
                self.arc(entry, &fork);
                let mut branch_exits = Vec::new();
                for (i, b) in branches.iter().enumerate() {
                    let bentry = format!("{fork}_branch_{}", i + 1);
                    self.place(&bentry, false, false);
                    self.arc(&fork, &bentry);
                    branch_exits.push(self.node(b, &bentry, None, None)?);
                }
                let join_key = self.generated("join", "builtin.join", join.clone());
                for be in &branch_exits {
                    self.arc(be, &join_key);
                }
                self.arc(&join_key, &out);
                Ok(out)
            }
            Node::Choice(branches) => {
                let out = exit.map(|s| s.to_string()).unwrap_or_else(|| {
                    self.counter += 1;
                    format!("after_choice_{}", self.counter)
                });
                self.place(&out, false, false);
                let whens: Vec<ContractExpr> =
                    branches.iter().filter_map(|(c, _)| c.clone()).collect();
                for (cond, branch) in branches {
                    let guard = match cond {
                        Some(e) => e.to_guard().ok_or_else(|| DslError {
                            message: "choice 'when' expression is not guard-expressible \
                                      (roots must be params/tokens)"
                                .into(),
                            line: 0,
                            col: 0,
                        })?,
                        None => {
                            let gs: Vec<Guard> = whens
                                .iter()
                                .map(|w| w.to_guard())
                                .collect::<Option<Vec<_>>>()
                                .ok_or_else(|| DslError {
                                    message: "choice 'else' needs guard-expressible 'when' \
                                              expressions; write an explicit guard instead"
                                        .into(),
                                    line: 0,
                                    col: 0,
                                })?;
                            Guard::Not {
                                arg: Box::new(match gs.len() {
                                    1 => gs.into_iter().next().unwrap(),
                                    _ => Guard::AnyOf { args: gs },
                                }),
                            }
                        }
                    };
                    let combined = match &extra_guard {
                        Some(g) => conjoin(vec![g.clone(), guard]),
                        None => guard,
                    };
                    self.node(branch, entry, Some(&out), Some(combined))?;
                }
                Ok(out)
            }
        }
    }
}

/// Parse + compile DSL source to IR. Pure: no registry lookup, no pinning
/// (pinning stays a server save-time act), no I/O. Compose with
/// `validate_template_with_handlers` / R2 analysis at publish.
pub fn compile(src: &str) -> Result<CompiledWorkflow, DslError> {
    let toks = lex(src)?;
    let mut parser = Parser { toks, pos: 0 };
    let ast = parser.parse_workflow()?;
    let mut c = Compiler::new();
    if let Some(body) = &ast.body {
        c.place("start", true, false);
        c.place("done", false, true);
        c.node(body, "start", Some("done"), None)?;
    } else if let Some(net) = &ast.net {
        let mut place_keys: HashSet<String> = HashSet::new();
        let mut transition_keys: HashSet<String> = HashSet::new();
        for item in net {
            match item {
                NetItem::Place(p, line, col) => {
                    if !place_keys.insert(p.key.clone()) {
                        return Err(DslError {
                            message: format!("duplicate place '{}'", p.key),
                            line: *line,
                            col: *col,
                        });
                    }
                    c.places.push(p.clone());
                }
                NetItem::Transition(step) => {
                    if !transition_keys.insert(step.key.clone()) {
                        return Err(DslError {
                            message: format!("duplicate transition '{}'", step.key),
                            line: step.line,
                            col: step.col,
                        });
                    }
                    let (t, contract) = step_transition(step, None);
                    c.spans.push((step.key.clone(), step.line, step.col));
                    c.add_transition(t, contract);
                }
                NetItem::Arc(a, line, col) => c.arcs.push((a.clone(), *line, *col)),
            }
        }
        for (a, line, col) in &c.arcs {
            let known = |k: &str| place_keys.contains(k) || transition_keys.contains(k);
            if !known(&a.from) || !known(&a.to) {
                return Err(DslError {
                    message: format!(
                        "arc {} -> {} references undeclared place/transition",
                        a.from, a.to
                    ),
                    line: *line,
                    col: *col,
                });
            }
            let from_is_place = place_keys.contains(&a.from);
            let to_is_place = place_keys.contains(&a.to);
            if from_is_place == to_is_place {
                return Err(DslError {
                    message: format!(
                        "arc {} -> {} must connect place<->transition (bipartite net)",
                        a.from, a.to
                    ),
                    line: *line,
                    col: *col,
                });
            }
        }
    }
    Ok(CompiledWorkflow {
        schema_version: IR_SCHEMA_VERSION.into(),
        name: ast.name,
        definition: TemplateDefinition {
            schema_version: TEMPLATE_SCHEMA_VERSION.into(),
            params: ast.params,
            places: c.places,
            transitions: c.transitions,
            arcs: c.arcs.into_iter().map(|(a, _, _)| a).collect(),
            bounds: ast.bounds,
            resource_policy: None,
        },
        contracts: c.contracts,
        source_spans: c.spans,
    })
}

// ---------- decompiler: IR -> DSL (canonical net form) ----------

fn value_dsl(v: &Value) -> String {
    match v {
        Value::Object(map) => {
            if map.len() == 1 {
                if let Some(Value::String(name)) = map.get("$param") {
                    return format!("params.{name}");
                }
            }
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .iter()
                .map(|k| {
                    let key = if k
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                        && !k.chars().next().is_some_and(|c| c.is_ascii_digit())
                    {
                        (*k).clone()
                    } else {
                        Value::String((*k).clone()).to_string()
                    };
                    format!("{key}: {}", value_dsl(&map[*k]))
                })
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
        Value::Array(items) => {
            format!(
                "[{}]",
                items.iter().map(value_dsl).collect::<Vec<_>>().join(", ")
            )
        }
        other => other.to_string(),
    }
}

fn args_dsl(args: &Value) -> String {
    match args {
        Value::Object(map) if !map.is_empty() => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .iter()
                .map(|k| format!("{k} = {}", value_dsl(&map[*k])))
                .collect();
            format!("({})", parts.join(", "))
        }
        _ => "()".into(),
    }
}

fn path_dsl(pointer: &str) -> String {
    pointer.trim_start_matches('/').replace('/', ".")
}

/// Precedence: || = 1, && = 2, ! = 3, atom = 4.
fn expr_dsl(e: &ContractExpr, parent_prec: u8) -> String {
    let (prec, s) = match e {
        ContractExpr::Always => (4, "exists(params)".to_string()),
        ContractExpr::Exists { path } => (4, format!("exists({})", path_dsl(path))),
        ContractExpr::Eq { path, value } => {
            (4, format!("{} == {}", path_dsl(path), value_dsl(value)))
        }
        ContractExpr::Neq { path, value } => {
            (4, format!("{} != {}", path_dsl(path), value_dsl(value)))
        }
        ContractExpr::In { path, values } => (
            4,
            format!(
                "{} in [{}]",
                path_dsl(path),
                values.iter().map(value_dsl).collect::<Vec<_>>().join(", ")
            ),
        ),
        ContractExpr::Gt { path, value } => (4, format!("{} > {}", path_dsl(path), value)),
        ContractExpr::Lt { path, value } => (4, format!("{} < {}", path_dsl(path), value)),
        ContractExpr::AllOf { args } => (
            2,
            args.iter()
                .map(|a| expr_dsl(a, 2))
                .collect::<Vec<_>>()
                .join(" && "),
        ),
        ContractExpr::AnyOf { args } => (
            1,
            args.iter()
                .map(|a| expr_dsl(a, 1))
                .collect::<Vec<_>>()
                .join(" || "),
        ),
        ContractExpr::Not { arg } => (3, format!("!{}", expr_dsl(arg, 3))),
    };
    if prec < parent_prec {
        format!("({s})")
    } else {
        s
    }
}

fn join_dsl(j: &JoinPolicyV1) -> Option<String> {
    match j {
        JoinPolicyV1::All {
            on_failure: OnFailure::Fail,
        } => None,
        JoinPolicyV1::All {
            on_failure: OnFailure::EmitPartial,
        } => Some("join all emit_partial".into()),
        JoinPolicyV1::Any {
            cancel_remaining,
            on_all_failed,
        } => {
            let mut s = "join any".to_string();
            if *cancel_remaining {
                s.push_str(" cancel");
            }
            if *on_all_failed == OnAllFailed::EmitEmpty {
                s.push_str(" emit_empty");
            }
            Some(s)
        }
        JoinPolicyV1::Quorum {
            min_count,
            cancel_remaining,
            on_quorum_unreachable,
        } => {
            let mut s = format!("join quorum {min_count}");
            if *cancel_remaining {
                s.push_str(" cancel");
            }
            if *on_quorum_unreachable == OnQuorumUnreachable::EmitPartial {
                s.push_str(" emit_partial");
            }
            Some(s)
        }
        JoinPolicyV1::BestEffort {
            deadline_ms,
            cancel_remaining,
            on_all_failed,
            on_deadline_no_success,
        } => {
            let mut s = "join best_effort".to_string();
            if let Some(d) = deadline_ms {
                s.push_str(&format!(" {d}"));
            }
            if *cancel_remaining {
                s.push_str(" cancel");
            }
            if *on_all_failed == OnAllFailed::EmitEmpty
                || *on_deadline_no_success == OnAllFailed::EmitEmpty
            {
                s.push_str(" emit_empty");
            }
            Some(s)
        }
    }
}

fn param_type_dsl(t: ParamType) -> &'static str {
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

/// Decompile a definition (+ contracts) to canonical DSL net form.
/// `resources` / `resource_policy` are emitted as labelled
/// `// unrepresentable in DSL v1:` comments (recompiling loses them).
pub fn decompile(name: &str, def: &TemplateDefinition, contracts: &[TransitionContract]) -> String {
    let mut out = String::new();
    out.push_str(&format!("workflow {name} {{\n"));
    for p in &def.params {
        out.push_str(&format!(
            "  param {}: {}",
            p.name,
            param_type_dsl(p.param_type)
        ));
        if p.required {
            out.push_str(" required");
        }
        if let Some(d) = &p.default {
            out.push_str(&format!(" = {}", value_dsl(d)));
        }
        if let Some(desc) = &p.description {
            out.push_str(&format!(" {}", Value::String(desc.clone())));
        }
        out.push_str(";\n");
    }
    if def.bounds != TemplateBounds::default() {
        out.push_str(&format!(
            "  bounds max_tokens={} max_dynamic_nodes={} max_depth={};\n",
            def.bounds.max_tokens, def.bounds.max_dynamic_nodes, def.bounds.max_depth
        ));
    }
    if let Some(rp) = &def.resource_policy {
        out.push_str(&format!(
            "  // unrepresentable in DSL v1: resource_policy = {}\n",
            serde_json::to_string(rp).unwrap_or_default()
        ));
    }
    out.push_str("  net {\n");
    for p in &def.places {
        out.push_str(&format!("    place {}", p.key));
        if p.is_start {
            out.push_str(" start");
        }
        if p.is_end {
            out.push_str(" end");
        }
        if let Some(c) = &p.color_set {
            out.push_str(&format!(" color {c}"));
        }
        if let Some(l) = &p.label {
            out.push_str(&format!(" label {}", Value::String(l.clone())));
        }
        out.push_str(";\n");
    }
    for t in &def.transitions {
        if let Some(r) = &t.resources {
            out.push_str(&format!(
                "    // unrepresentable in DSL v1: transition {} resources = {}\n",
                t.key,
                serde_json::to_string(r).unwrap_or_default()
            ));
        }
        let leaf = if t.handler_key == AGENT_TASK_HANDLER {
            format!("agent_task{}", args_dsl(&t.args))
        } else if t.handler_key == SUBWORKFLOW_HANDLER {
            let wf = t
                .args
                .get("workflow")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            let mut rest = match &t.args {
                Value::Object(m) => {
                    let mut m = m.clone();
                    m.remove("workflow");
                    Value::Object(m)
                }
                other => other.clone(),
            };
            if !rest.is_object() {
                rest = json!({});
            }
            format!("subworkflow {wf}{}", args_dsl(&rest))
        } else if t.handler_schema_version != 1 {
            format!(
                "handler {}@{}{}",
                t.handler_key,
                t.handler_schema_version,
                args_dsl(&t.args)
            )
        } else {
            format!("handler {}{}", t.handler_key, args_dsl(&t.args))
        };
        out.push_str(&format!("    transition {} = {leaf}", t.key));
        if let Some(l) = &t.label {
            out.push_str(&format!(" label {}", Value::String(l.clone())));
        }
        let contract = contracts.iter().find(|c| c.transition == t.key);
        // The guard may already contain the requires projection; strip it
        // so recompiling does not duplicate the clause.
        let mut guard = t.guard.clone();
        if let Some(req) = contract
            .and_then(|c| c.requires.as_ref())
            .and_then(|r| r.to_guard())
        {
            guard = match &guard {
                g if *g == req => Guard::Always,
                Guard::AllOf { args } => {
                    let rest: Vec<Guard> = args.iter().filter(|a| **a != req).cloned().collect();
                    conjoin(rest)
                }
                g => g.clone(),
            };
        }
        if guard != Guard::Always {
            out.push_str(&format!(
                " guard {}",
                expr_dsl(&ContractExpr::from_guard(&guard), 0)
            ));
        }
        if let Some(j) = join_dsl(&t.join) {
            out.push_str(&format!(" {j}"));
        }
        if t.retry != RetrySpec::default() {
            out.push_str(&format!(" retry {}", t.retry.max_attempts));
            if t.retry.backoff_ms > 0 {
                out.push_str(&format!(" backoff {}", t.retry.backoff_ms));
            }
        }
        if let Some(ms) = t.timeout_ms {
            out.push_str(&format!(" timeout {ms}"));
        }
        if let Some(ms) = t.delay_ms {
            out.push_str(&format!(" delay {ms}"));
        }
        if let Some(ep) = &t.error_place {
            out.push_str(&format!(" on_error {ep}"));
        }
        for m in &t.output_mappings {
            match (&m.from, &m.literal) {
                (Some(from), _) => out.push_str(&format!(
                    " map {} <- {}",
                    Value::String(m.to.clone()),
                    Value::String(from.clone())
                )),
                (None, Some(lit)) => out.push_str(&format!(
                    " map {} <- literal {}",
                    Value::String(m.to.clone()),
                    value_dsl(lit)
                )),
                (None, None) => out.push_str(&format!(
                    " map {} <- literal null",
                    Value::String(m.to.clone())
                )),
            }
        }
        if let Some(pin) = &t.handler_pin {
            out.push_str(&format!(
                " pin registry={} version={} commit={} source_hash={}",
                Value::String(pin.registry_id.clone()),
                Value::String(pin.version.clone()),
                Value::String(pin.commit_sha.clone()),
                Value::String(pin.source_hash.clone())
            ));
        }
        if let Some(c) = contract {
            if let Some(r) = &c.requires {
                out.push_str(&format!(" requires {}", expr_dsl(r, 0)));
            }
            if let Some(e) = &c.ensures {
                out.push_str(&format!(" ensures {}", expr_dsl(e, 0)));
            }
            if !c.effects.is_empty() {
                out.push_str(&format!(" effects [{}]", c.effects.join(", ")));
            }
        }
        out.push_str(";\n");
    }
    for a in &def.arcs {
        if a.read {
            out.push_str(&format!("    arc {} -read-> {};\n", a.from, a.to));
        } else {
            out.push_str(&format!("    arc {} -> {};\n", a.from, a.to));
        }
    }
    out.push_str("  }\n}\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::template::{
        latest_file_first_row_definition, validate_template, validate_template_with_handlers,
        EffectClass, HandlerSpec, RegisteredHandler,
    };

    const DEMO: &str = r#"
workflow commentary_episode {
  param topic: string required "episode topic / source hint";
  param style: string = "plain";
  param publish: boolean = false;
  seq {
    step preflight = handler ai.raxor.nip.preflight() effects [local_idempotent];
    step select = agent_task(profile_id = "default",
        instruction = "Select one fresh episode")
      ensures exists(output.source_id)
      effects [external_non_idempotent];
    step extract = handler ai.raxor.nip.extract_claims(min_tier = "tier1_onnx")
      ensures exists(output.claims) effects [pure];
    step review = agent_task(profile_id = "default", instruction = "Verify claims")
      requires exists(tokens.after_extract.claims)
      ensures output.tier == "tier2_llm"
      effects [external_non_idempotent];
    parallel {
      step beats = handler ai.raxor.nip.make_beats() effects [pure];
      step cover = handler ai.raxor.nip.make_cover() effects [local_idempotent];
    };
    choice {
      when params.publish == true =>
        step publish_pack = handler ai.raxor.nip.publish_pack()
          effects [external_non_idempotent, network];
      else =>
        step draft_pack = handler builtin.map(set = {draft: true}) effects [pure];
    };
  }
}
"#;

    #[test]
    fn demo_compiles_with_contracts_and_structure() {
        let cw = compile(DEMO).unwrap();
        assert_eq!(cw.name, "commentary_episode");
        assert_eq!(cw.definition.params.len(), 3);
        assert!(cw.definition.params[0].required);
        let keys: Vec<&str> = cw
            .definition
            .transitions
            .iter()
            .map(|t| t.key.as_str())
            .collect();
        assert!(keys.contains(&"preflight") && keys.contains(&"publish_pack"));
        assert!(keys.iter().any(|k| k.starts_with("__fork_")));
        assert!(keys.iter().any(|k| k.starts_with("__join_")));
        // agent_task leaf + ensures contract
        let select = cw.definition.transition("select").unwrap();
        assert_eq!(select.handler_key, "raxor.agent_task");
        let review_c = cw
            .contracts
            .iter()
            .find(|c| c.transition == "review")
            .unwrap();
        assert_eq!(
            review_c.ensures,
            Some(ContractExpr::Eq {
                path: "/output/tier".into(),
                value: json!("tier2_llm")
            })
        );
        // requires projected to guard
        let review = cw.definition.transition("review").unwrap();
        assert_eq!(
            review.guard,
            Guard::Exists {
                path: "/tokens/after_extract/claims".into()
            }
        );
        // choice guards: when / else-not
        let publish = cw.definition.transition("publish_pack").unwrap();
        assert_eq!(
            publish.guard,
            Guard::Eq {
                path: "/params/publish".into(),
                value: json!(true)
            }
        );
        let draft = cw.definition.transition("draft_pack").unwrap();
        assert!(matches!(draft.guard, Guard::Not { .. }));
        // start/done places
        assert!(cw.definition.place("start").unwrap().is_start);
        assert!(cw.definition.place("done").unwrap().is_end);
        assert_eq!(cw.source_spans.len(), 8);
    }

    #[test]
    fn builtin_workflow_validates() {
        let src = r#"workflow latest {
          param directory: string = ".";
          seq {
            step find = handler builtin.latest_file(directory = params.directory)
              retry 2 effects [local_idempotent];
            step read = handler builtin.read_first_line() effects [local_idempotent];
          }
        }"#;
        let cw = compile(src).unwrap();
        validate_template(&cw.definition).unwrap();
        // $param placeholder round-trips through decompile
        let text = decompile(&cw.name, &cw.definition, &cw.contracts);
        assert!(text.contains("params.directory"), "{text}");
        let cw2 = compile(&text).unwrap();
        assert_eq!(cw.definition, cw2.definition);
        assert_eq!(cw.contracts, cw2.contracts);
    }

    #[test]
    fn structured_round_trip_is_fixed_point() {
        let cw = compile(DEMO).unwrap();
        let text = decompile(&cw.name, &cw.definition, &cw.contracts);
        let cw2 = compile(&text).unwrap_or_else(|e| panic!("{e}\n{text}"));
        assert_eq!(cw.definition, cw2.definition);
        assert_eq!(cw.contracts, cw2.contracts);
        // second decompile identical text
        assert_eq!(text, decompile(&cw2.name, &cw2.definition, &cw2.contracts));
    }

    #[test]
    fn seeded_definition_round_trips() {
        let def = latest_file_first_row_definition(".", false);
        let text = decompile("latest_file_first_row", &def, &[]);
        let cw = compile(&text).unwrap_or_else(|e| panic!("{e}\n{text}"));
        assert_eq!(def, cw.definition);
    }

    #[test]
    fn net_form_round_trips_rich_transition() {
        let src = r#"workflow rich {
          param n: integer = 3;
          bounds max_tokens=64 max_dynamic_nodes=4 max_depth=2;
          net {
            place start start color Source label "Start";
            place mid;
            place done end;
            place failed end;
            transition a = handler ai.raxor.nip.extract_claims@2(limit = 10, tags = ["x"])
              label "Extract" guard params.n > 1 && !(tokens.start.tier in ["tier0_lexicon"])
              join quorum 2 cancel emit_partial retry 3 backoff 250 timeout 5000 delay 10
              on_error failed map "/tier" <- "/tokens/start/tier" map "/src" <- "dsl"
              pin registry="nip" version="1.0.0" commit="abc" source_hash="def"
              requires exists(tokens.start.id)
              ensures exists(output.claims) && output.count > 0
              effects [pure, fs.read];
            transition b = subworkflow commentary_episode(topic = "x");
            arc start -> a;
            arc a -> mid;
            arc mid -read-> b;
            arc b -> done;
          }
        }"#;
        let cw = compile(src).unwrap();
        let a = cw.definition.transition("a").unwrap();
        assert_eq!(a.handler_schema_version, 2);
        assert_eq!(a.handler_pin.as_ref().unwrap().registry_id, "nip");
        let b = cw.definition.transition("b").unwrap();
        assert_eq!(b.handler_key, SUBWORKFLOW_HANDLER);
        assert_eq!(b.args["workflow"], json!("commentary_episode"));
        let text = decompile(&cw.name, &cw.definition, &cw.contracts);
        let cw2 = compile(&text).unwrap_or_else(|e| panic!("{e}\n{text}"));
        assert_eq!(cw.definition, cw2.definition);
        assert_eq!(cw.contracts, cw2.contracts);
    }

    #[test]
    fn literal_string_mappings_round_trip() {
        // Wave 2 editor prefill exposed this: the seeded sample
        // template maps literal "demo", which decompiled to
        // `map "/kind" <- "demo"` and recompiled as an invalid
        // from-pointer. Literal mappings now carry the `literal`
        // keyword; bare non-pointer strings also read as literals.
        let src = r#"workflow w {
          seq {
            step a = handler builtin.map()
              map "/kind" <- literal "demo"
              map "/ptr" <- literal "/looks/like/pointer"
              map "/legacy" <- "bare"
              map "/copied" <- "/params/name";
          }
        }"#;
        let cw = compile(src).unwrap();
        let mappings = &cw.definition.transition("a").unwrap().output_mappings;
        assert_eq!(mappings[0].literal, Some(json!("demo")));
        assert_eq!(mappings[1].literal, Some(json!("/looks/like/pointer")));
        assert_eq!(mappings[2].literal, Some(json!("bare")));
        assert_eq!(mappings[3].from.as_deref(), Some("/params/name"));
        let text = decompile(&cw.name, &cw.definition, &cw.contracts);
        assert!(text.contains("map \"/kind\" <- literal \"demo\""), "{text}");
        let cw2 = compile(&text).unwrap();
        assert_eq!(cw.definition, cw2.definition);
    }

    #[test]
    fn guard_variants_round_trip() {
        for expr in [
            "params.a == 1",
            "params.a != \"x\" || params.b < 2.5",
            "exists(tokens.p.f) && params.c in [1, 2]",
            "!(params.a == true)",
        ] {
            let src = format!(
                "workflow w {{ param a: integer = 1; seq {{ \
                 step s = handler builtin.map() guard {expr}; }} }}"
            );
            let cw = compile(&src).unwrap();
            let text = decompile(&cw.name, &cw.definition, &cw.contracts);
            let cw2 = compile(&text).unwrap_or_else(|e| panic!("{e}\n{text}"));
            assert_eq!(cw.definition, cw2.definition, "expr: {expr}");
        }
    }

    #[test]
    fn parallel_join_policy_and_nested_seq() {
        let src = r#"workflow w {
          parallel join quorum 2 {
            seq {
              step a = handler builtin.map();
              step b = handler builtin.map();
            };
            step c = handler builtin.map();
            step d = handler builtin.map();
          }
        }"#;
        let cw = compile(src).unwrap();
        let join = cw
            .definition
            .transitions
            .iter()
            .find(|t| t.handler_key == "builtin.join")
            .unwrap();
        assert!(matches!(
            join.join,
            JoinPolicyV1::Quorum { min_count: 2, .. }
        ));
        let text = decompile(&cw.name, &cw.definition, &cw.contracts);
        assert_eq!(cw.definition, compile(&text).unwrap().definition);
    }

    #[test]
    fn ir_json_round_trip() {
        let cw = compile(DEMO).unwrap();
        let v = cw.to_ir_json();
        assert_eq!(v["schema_version"], json!(IR_SCHEMA_VERSION));
        assert_eq!(
            v["definition"]["schema_version"],
            json!(TEMPLATE_SCHEMA_VERSION)
        );
        let back = CompiledWorkflow::from_ir_json(&v).unwrap();
        assert_eq!(back.definition, cw.definition);
        assert_eq!(back.contracts, cw.contracts);
        assert!(CompiledWorkflow::from_ir_json(&json!({"schema_version": "nope"})).is_err());
    }

    #[test]
    fn unrepresentable_resources_labelled_comment() {
        let mut def = latest_file_first_row_definition(".", false);
        def.transitions[0].resources = Some(crate::template::ResourceSpec {
            cpu_class: Some("small".into()),
            ..Default::default()
        });
        let text = decompile("w", &def, &[]);
        assert!(
            text.contains("unrepresentable in DSL v1: transition latest_file resources"),
            "{text}"
        );
        // recompiling loses resources, as the comment says
        let cw = compile(&text).unwrap();
        assert!(cw.definition.transitions[0].resources.is_none());
    }

    #[test]
    fn errors_carry_line_col() {
        let cases: &[(&str, &str)] = &[
            ("workflow w { seq { step a = handler builtin.map( } }", "expected"),
            ("workflow w {\n  param x: bogus;\n}", "unknown param type"),
            ("workflow w { seq { step a = handler builtin.map() effects [magic]; } }", "unknown effect atom"),
            ("workflow w { seq { step a = handler builtin.map() ensures exists(tokens.p.x); } }", "ensures path"),
            ("workflow w { seq { step a = handler builtin.map() requires output.x == 1; } }", "requires path"),
            ("workflow w { seq { step a = handler builtin.map(); step a = handler builtin.map(); } }", "duplicate step key"),
            ("workflow w { param x: string = 3; seq { step a = handler builtin.map(); } }", "does not match type"),
            ("workflow w { seq { step a = handler builtin.map(label = \"unterminated); } }", "unterminated string"),
            ("workflow w { net { place a; arc a -> missing; } }", "undeclared"),
            ("notaworkflow", "expected 'workflow'"),
        ];
        for (src, needle) in cases {
            let e = compile(src).unwrap_err();
            assert!(
                e.message.contains(needle),
                "{src:?} -> {e}, wanted {needle:?}"
            );
            assert!(e.line >= 1, "{e}");
        }
        // line/col actually point at the bad type on line 2
        let e = compile("workflow w {\n  param x: bogus;\n}").unwrap_err();
        assert_eq!((e.line, e.col), (2, 12));
    }

    #[test]
    fn example_file_compiles_and_round_trips() {
        let src = include_str!("../../../examples/dsl/commentary-episode.raxor");
        let cw = compile(src).unwrap();
        assert_eq!(cw.name, "commentary_episode");
        let text = decompile(&cw.name, &cw.definition, &cw.contracts);
        assert_eq!(cw.definition, compile(&text).unwrap().definition);
    }

    #[test]
    fn nip_demo_compiles_validates_with_fixture_handlers_and_round_trips() {
        // Wave 5: full demo DSL over the ai.raxor.nip.* seed family.
        // Fixture RegisteredHandlers stand in for the (not yet pushed /
        // registered) seed repo; pins are injected as save-time auto-pin
        // would. This proves compile+validate shape only — real handler
        // execution awaits LI push approval + registration (L3/L5).
        const SEED: [&str; 14] = [
            "preflight",
            "gather_sources",
            "fetch_transcript",
            "asr",
            "extract_claims",
            "resolve_entities",
            "make_beats",
            "visual_plan",
            "tts",
            "render",
            "make_cover",
            "qa_check",
            "publish_pack",
            "entity_features",
        ];
        let src = include_str!("../../../examples/dsl/commentary-episode-full.raxor");
        let mut cw = compile(src).unwrap();
        assert_eq!(cw.name, "commentary_episode_full");
        let used: std::collections::HashSet<&str> = cw
            .definition
            .transitions
            .iter()
            .filter_map(|t| t.handler_key.strip_prefix("ai.raxor.nip."))
            .collect();
        assert_eq!(
            used,
            SEED.iter().copied().collect(),
            "demo must use every seed handler"
        );
        // Publish gate is contractual: publish_pack requires qa_pass.
        let publish = cw
            .contracts
            .iter()
            .find(|c| c.transition == "publish_pack")
            .unwrap();
        assert!(publish.requires.is_some() && publish.ensures.is_some());
        let pin = |key: &str| HandlerPin {
            registry_id: "fixture-nip".into(),
            version: "0.1.0".into(),
            commit_sha: "fixture".into(),
            source_hash: format!("fixture-{key}"),
        };
        let fixture: Vec<RegisteredHandler> = SEED
            .iter()
            .map(|name| {
                let key = format!("ai.raxor.nip.{name}");
                RegisteredHandler {
                    spec: HandlerSpec {
                        handler_key: key.clone(),
                        schema_version: 1,
                        input_schema: json!({"type": "object"}),
                        output_schema: json!({"type": "object"}),
                        effect_class: EffectClass::LocalIdempotent,
                        supports_cancel: true,
                        retryable_error_classes: vec![],
                    },
                    pin: Some(pin(&key)),
                    mutating: false,
                    name: (*name).into(),
                    description: "fixture".into(),
                    tags: vec!["nip".into()],
                    workspace_permission: "write".into(),
                    network: true,
                }
            })
            .collect();
        for t in &mut cw.definition.transitions {
            if t.handler_key.starts_with("ai.raxor.nip.") {
                t.handler_pin = Some(pin(&t.handler_key.clone()));
            }
        }
        validate_template_with_handlers(&cw.definition, &fixture)
            .unwrap_or_else(|e| panic!("demo must validate with fixture handlers: {e:?}"));
        let text = decompile(&cw.name, &cw.definition, &cw.contracts);
        assert_eq!(cw.definition, compile(&text).unwrap().definition);
    }

    #[test]
    fn python_sdk_shape_ir_parses() {
        // Shape emitted by sdk/python/raxor_workflow.py (explicit guard/join/
        // retry, contracts sidecar) must parse as the same IR contract.
        let v = json!({
            "schema_version": "raxor.workflow-ir.v1",
            "name": "w",
            "definition": {
                "schema_version": "raxor.workflow-template.v1",
                "params": [{"name": "topic", "type": "string", "required": true}],
                "places": [{"key": "start", "is_start": true, "is_end": false},
                           {"key": "done", "is_start": false, "is_end": true}],
                "transitions": [{"key": "review", "handler_key": "raxor.agent_task",
                    "handler_schema_version": 1,
                    "args": {"profile_id": "default", "instruction": "Verify"},
                    "guard": {"op": "always"},
                    "join": {"kind": "all", "on_failure": "fail"},
                    "retry": {"max_attempts": 1, "backoff_ms": 0}}],
                "arcs": [{"from": "start", "to": "review", "read": false},
                         {"from": "review", "to": "done", "read": false}],
                "bounds": {"max_tokens": 1024, "max_dynamic_nodes": 0, "max_depth": 0}
            },
            "contracts": [{"transition": "review",
                "ensures": {"op": "eq", "path": "/output/tier", "value": "tier2_llm"},
                "effects": ["external_non_idempotent"]}]
        });
        let cw = CompiledWorkflow::from_ir_json(&v).unwrap();
        assert_eq!(cw.contracts.len(), 1);
        validate_template(&cw.definition).unwrap();
    }

    #[test]
    fn truncated_inputs_never_panic() {
        for n in 0..DEMO.len() {
            let _ = compile(&DEMO[..n]);
        }
        for junk in [
            "",
            "}",
            "{{{{",
            "workflow",
            "workflow w {",
            "\"",
            "step a =",
        ] {
            assert!(compile(junk).is_err(), "{junk:?}");
        }
    }
}
