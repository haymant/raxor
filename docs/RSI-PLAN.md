# RAXOR RSI plan — DSL, contracts, token lake, NIP handlers, demo

Status: plan + Wave 0/1/2 implementation record, 2026-12-27. Baseline commit
`1a2dfe4`. This document is the comprehensive plan LI asked for; it does not
by itself authorise waves beyond Wave 0+1, and it claims nothing green.
Evidence vocabulary is `docs/TEST-PROFILE.md` throughout: **V** = VM-verifiable
(assistant-owned), **L1–L7** = LI-Mac evidence only LI can produce, **X** =
external auth/accounts. VM-green is never green.

Companion documents: `docs/RSI-VISION.md` (why; R1–R7 status),
`docs/RSI-DEMO-COMMENTARY.md` (the demo this plan serves),
`docs/HANDLER-REGISTRY.md` (script handlers as built),
`docs/WORKFLOW-ADR.md` / `docs/WORKFLOW-ANALYSIS.md` /
`docs/WORKFLOW-AUTONOMOUS.md` (IR, static analysis, conversion gates),
`docs/TEST-PROFILE.md` (who proves what), `docs/VERIFY.md` (paste-back steps).

New external fact (LI, 2026-12-27): LI created
**github.com/haymant/raxor-nip-handlers** as the RSI handler-registry repo for
the NIP/commentary handler family, namespace **`ai.raxor.nip.*`**. Nothing in
this plan pushes to it; §6 gives the registration/seed procedure and the
approval points.

---

## 0. The one-paragraph shape

RAXOR already has the hard parts: a typed Petri workflow IR
(`TemplateDefinition` in `crates/raxor-workflow/src/template.rs`, schema
`raxor.workflow-template.v1`), static analyses over that IR
(`analysis.rs`, R2), conversion from chat history with dry-run equivalence
gates (`conversion.rs` + autonomous publish), a git handler registry with
pinned script handlers (Python/TypeScript/Bash, `handler.toml` specs,
`HandlerPin`), `/r[workflow](params)` invocation (R1), enhancement/mining
(R3), a sandboxed executor backend (R4, escape gate still L4), signed
packages with install-time grant review (R5), service workflows (R6), and a
federated marketplace index (R7). What is missing for the RSI demo and for
maintainability is the **authoring and contract layer**: a human-reviewable
text form of a workflow (the DSL, §2), contracts on transitions that are
checked statically where possible and monitored at runtime where not (§3, §7),
a canonical typed store for the domain tokens the demo manipulates
(sources/claims/entities/features, §5), and the seed handler family that wraps
rehab-video-maker / fina capabilities (§6). The IR stays the contract; the DSL
is one optional surface over it (§10, the CORBA lesson).

Design invariants inherited, not re-litigated here:

1. **Recursion over artifacts, never silent core self-modification**
   (RSI-VISION). Learned/converted/enhanced workflows and handlers are data
   under review gates: equivalence evidence or human review before publish,
   grants never self-granted, autonomous publish only for deterministic,
   fully-proven (non-mocked) conversions.
2. **Petri projection ≠ executable template.** The projection remains the
   formal observability mapping for conversation history (readonly tools
   append provenance, only state-changing writes bump context version);
   executable templates are the separate deterministic path. The DSL compiles
   to the executable template IR only.
3. **Tier labels stay explicit** (fina-scraper rule). Fast-glance extraction
   (`tier0_lexicon`/`tier1_onnx`) never silently becomes `tier2_llm` /
   human-verified. Guards and contracts must be able to say so (§5.3).
4. **Point-in-time honesty.** `known_at <= as_of` discipline, reconstruction
   labelling on backloads, `could_not_run` / `could_not_derive` as correct
   first-class outcomes. No thesis or backtest on fast-glance data or
   look-ahead.
5. **Exports are best-effort redacted, never proven clean.** Every new export
   surface (DSL text, IR JSON, token-lake export, handler seed) is checked
   against the known redaction flaw class before delivery.
6. **A panel/path existing is not evidence anything feeds it.** Every wave
   names its producer and the test that exercises the producer, not just the
   surface (the unwired-features lesson).

---

## 1. Where we are (grounding in actual types)

`crates/raxor-workflow/src/template.rs` is the IR. The types the DSL must
compile to, verbatim:

- `TemplateDefinition { schema_version, params: Vec<ParamSpec>,
  places: Vec<TemplatePlace>, transitions: Vec<TemplateTransition>,
  arcs: Vec<TemplateArc>, bounds: TemplateBounds,
  resource_policy: Option<ResourcePolicy> }`
- `ParamSpec { name, type: ParamType, required, default, description }`,
  `ParamType = string|number|integer|boolean|object|array|secret_ref`
  (secret_ref values are `{"secret_ref": …}`; plaintext never in a template).
- `TemplatePlace { key, label, is_start, is_end, color_set }` — `color_set`
  is the typed-token hook §5 builds on.
- `TemplateTransition { key, label, handler_key, handler_schema_version,
  args: Value, guard: Guard, join: JoinPolicyV1, retry: RetrySpec,
  output_mappings: Vec<Mapping>, error_place, delay_ms, timeout_ms,
  resources: Option<ResourceSpec>, handler_pin: Option<HandlerPin> }`.
- `Guard` — typed AST, never a source string: `Always | Exists{path} |
  Eq/Neq{path,value} | In{path,values} | Gt/Lt{path,value} |
  AllOf/AnyOf{args} | Not{arg}`. Paths are JSON Pointers rooted at
  `/params/…` or `/tokens/<input-place-key>/…` (`EvalContext::resolve`).
  Bounds: depth ≤ 16, nodes ≤ 128 (`MAX_GUARD_DEPTH/NODES`).
- `Mapping { to, from | literal }` — field-copy / literal only.
- `JoinPolicyV1 = All{on_failure} | Any{cancel_remaining,on_all_failed} |
  Quorum{min_count,…} | BestEffort{deadline_ms,…}` (§7.2 semantics in
  `evaluate_join`).
- `HandlerPin { registry_id, version, commit_sha, source_hash }` — exact pin;
  auto-pinned at save, stale pins rejected, pinned execution survives sync/
  archival (HANDLER-REGISTRY.md).
- `EffectClass = pure | local_idempotent | external_non_idempotent` on
  `HandlerSpec`; builtin registry includes `builtin.validate/map/join/
  copy_artifact/latest_file/read_first_line`, `raxor.agent_task`
  (external_non_idempotent), `raxor.subagent_dispatch`.
- Hard caps: 128 places / 128 transitions / 512 arcs / 64 params,
  256 KiB template, attempts ≤ 5 (`MAX_*` constants).
- `validate_template` / `validate_template_with_handlers` are the publish
  gate; `template_content_hash` (canonical JSON + sha256) is revision
  identity; `analysis.rs` adds reachability/deadlock/guard-satisfiability/
  effect-dataflow findings, error findings block publish (R2).

There is **no workflow name and no contract field in `TemplateDefinition`
today**. Wave 1 therefore defines the compiled unit as a sidecar envelope
(§2.5): `{ name, definition, contracts }`, serialised as
`raxor.workflow-ir.v1` JSON. Adding contracts *inside* the template schema is
a later, deliberate schema-version decision (Wave 3, §9) — not smuggled in.

UI grounding: `@raxor.ai/ui` already depends on CodeMirror 6
(`codemirror`, `@codemirror/state|view|language`, `lang-json|javascript|
python`, `legacy-modes`) and CodeMirror JSON/script editors already exist in
the workflow editor (diagram-centric, conversion readonly in main diagram +
right inspector). §4 extends that, it does not introduce a second editor stack.

---

## 2. The workflow DSL

### 2.1 Purpose and non-purpose

Purpose: a workflow skeleton that a human (LI) can read, diff in git, review
in a pull request, and edit without the diagram; that an agent can draft and
the validator can reject precisely; and that makes contracts (§3) first-class
text instead of inspector form fields. The demo skeleton
(preflight → select → fetch/ASR → extract → review → script → beats →
visual-plan → TTS → render → QA → publish-pack) should fit on one screen.

Non-purpose: a general-purpose programming language. No loops with mutable
state, no user functions, no string interpolation into guards, no arbitrary
computation. Computation lives in handlers; judgement lives in `agent_task`;
the DSL is composition + contracts only. Anything the DSL cannot express
remains expressible in IR JSON / SDK builders (§2.6) — the DSL is optional
(§10).

### 2.2 Grammar (v1, as implemented in Wave 1)

Hand-written lexer + recursive-descent parser
(`crates/raxor-workflow/src/dsl.rs`). No parser-generator dependency: the
grammar is small, error messages must be human with line/column, and the same
grammar must be re-implementable for the Lezer editor grammar (§4) without a
codegen toolchain in the loop.

```text
workflow    := "workflow" IDENT "{" item* "}"
item        := param | bounds | body | net
param       := "param" IDENT ":" TYPE ("required")? ("=" literal)?
               (STRING)? ";"                      (* trailing string = description *)
bounds      := "bounds" (IDENT "=" INT)* ";"
body        := node                                (* structured composition *)
net         := "net" "{" net_item* "}"            (* explicit places/arcs *)
node        := "seq" "{" node (";" node)* ";"? "}"
             | "parallel" ("join" join_policy)? "{" node (";" node)* ";"? "}"
             | "choice" "{" branch (";" branch)* ";"? "}"
             | step
branch      := "when" expr "=>" node | "else" "=>" node
step        := "step" IDENT "=" leaf clause* ";"
leaf        := "handler" HANDLER_KEY ("@" INT)? ("(" args ")")?
             | "agent_task" "(" args ")"
             | "subworkflow" IDENT ("(" args ")")?
clause      := "label" STRING
             | "requires" expr
             | "ensures" expr
             | "effects" "[" IDENT ("," IDENT)* "]"
             | "guard" expr
             | "join" join_policy
             | "retry" INT ("backoff" INT)?
             | "timeout" INT | "delay" INT
             | "on_error" IDENT
             | "map" STRING "<-" (STRING | "literal" value)
             | "pin" pin_args
args        := IDENT "=" value ("," IDENT "=" value)*
value       := literal | "[" value,… "]" | "{" IDENT ":" value,… "}"
             | "params" "." IDENT                 (* -> {"$param": name} *)
expr        := or_expr
or_expr     := and_expr ("||" and_expr)*
and_expr    := unary ("&&" unary)*
unary       := "!" unary | "(" expr ")" | atom
atom        := "exists" "(" path ")"
             | path ("=="|"!="|">"|"<") literal
             | path "in" "[" literal,… "]"
             | path                               (* existence *)
path        := ("params"|"tokens"|"output") ("." IDENT)+
net_item    := "place" IDENT ("start"|"end"|"color" IDENT|"label" STRING)* ";"
             | "transition" IDENT "=" leaf clause* ";"
             | "arc" IDENT "->" IDENT ";"
             | "arc" IDENT "-read->" IDENT ";"
join_policy := "all" | "any" | "quorum" INT | "best_effort" (INT)?
```

Comments: `//` line comments. Identifiers: `[A-Za-z_][A-Za-z0-9_-]*`;
handler keys are dotted (`ai.raxor.nip.extract_claims`). Literals: JSON
strings/numbers/booleans/null. Keywords are contextual (a step may be named
`review`; a param may not be named `workflow`).

Example (demo-shaped, abbreviated):

```raxor
workflow commentary_episode {
  param topic: string required "episode topic / source hint";
  param style: string = "plain";
  param tone: string = "measured";
  param publish: boolean = false;

  seq {
    step preflight = handler ai.raxor.nip.preflight()
      effects [local_idempotent];
    step select = agent_task(profile_id = "default",
        instruction = "Select one fresh episode; consult used-episodes ledger")
      requires exists(tokens.start)
      ensures exists(output.source_id)
      effects [external_non_idempotent];
    step extract = handler ai.raxor.nip.extract_claims(min_tier = "tier1_onnx")
      requires exists(output) == false || true   // see §3.2 on roots
      ensures exists(output.claims)
      effects [pure];
    step review = agent_task(profile_id = "default",
        instruction = "Verify claims against transcript spans; set tier")
      ensures output.tier == "tier2_llm"
      effects [external_non_idempotent];
    parallel {
      step beats = handler ai.raxor.nip.make_beats() effects [pure];
      step cover = handler ai.raxor.nip.make_cover() effects [local_idempotent];
    };
    choice {
      when params.publish == true =>
        step publish_pack = handler ai.raxor.nip.publish_pack()
          requires tokens.after_review.qa_pass == true
          effects [external_non_idempotent, network];
      else =>
        step draft_pack = handler builtin.map(set = {draft: true})
          effects [pure];
    };
  }
}
```

(Path roots in `requires` refer to the transition's input tokens/params;
`output.…` is legal only in `ensures`. The compiler rejects wrong roots with
line/col — see §3.2. The `extract` line above is deliberately the kind of
thing the linter should flag as vacuous; contracts are reviewed text, not
decoration.)

### 2.3 Compilation to IR

`compile(source) -> Result<CompiledWorkflow, DslError>` where
`CompiledWorkflow { name, definition: TemplateDefinition,
contracts: Vec<TransitionContract> }`.

Structured composition lowers to places/transitions/arcs deterministically:

- **seq**: entry place `start`; each step consumes the current place and
  produces `after_<step>`; final place renamed/marked `done` (`is_end`).
  Place keys are derived from step keys, so diffs of compiled IR are stable
  and the diagram labels match the text.
- **parallel**: a generated `builtin.map` fork transition
  (`__fork_<n>`) produces one branch-entry place per branch; branch exits
  feed a generated `builtin.join` transition (`__join_<n>`) carrying the
  declared join policy (default `all`). This is honest Petri semantics: a
  single token in one place is *competition*, not fork, so fork/join are
  explicit transitions the analysis pass can see — not hidden engine magic.
- **choice**: every branch consumes the same entry place and produces to the
  same exit place; `when` expressions become the first transition's `Guard`
  (compiled via §3.2); `else` becomes `Not(any_of(other whens))` when all
  whens are guard-expressible, otherwise a labelled compile error asking for
  an explicit guard (never a silently-wrong net). Guard disjointness/
  exhaustiveness is an analysis/lint concern (R2 guard satisfiability), not
  assumed.
- **handler leaf** → `handler_key` (+ `@n` → `handler_schema_version`),
  args object → `args`. `params.x` arg values compile to
  `{"$param": "x"}` placeholders: the IR has no param-reference value type
  today, script-handler input merging already supplies params at runtime
  (HANDLER-REGISTRY: input-token < params < args), and the placeholder
  round-trips through the decompiler. Resolving `$param` in the executor is
  Wave 3 work, labelled as such — Wave 1 does not pretend it runs.
- **agent_task leaf** → `handler_key = "raxor.agent_task"`, args validated
  against the existing agent-arg allowlist at template-validation time
  (`profile_id`, `instruction`, `context_policy`, …). The DSL adds no new
  agent surface.
- **subworkflow leaf** → `handler_key = "raxor.subworkflow"`,
  `args = {workflow: <name>, …}`. **Honest gap:** no such handler is
  registered in the builtin registry today, so a template containing it
  fails `validate_template` with unknown-handler until Wave 4 wires
  sub-workflow dispatch (or inlines the referenced revision at publish).
  The DSL parses/compiles/decompiles it now so the syntax is stable; the
  plan does not claim it executes.
- **requires** → contract (§3) **and**, when guard-expressible, the
  transition `guard` (conjoined with any explicit `guard` clause and any
  `choice` guard). One source of truth in text; two projections in IR.
- **ensures / effects** → contract sidecar only (§3). Effects are validated
  against a known atom set (`pure`, `local_idempotent`,
  `external_non_idempotent`, `fs.read`, `fs.write`, `network`, `gpu`,
  `approval`) so typos fail at compile, not at audit.
- **net block** → places/transitions/arcs in declaration order, verbatim.
  This is the decompiler's output form (§2.4) and the escape hatch for nets
  structured composition cannot express (read arcs, multi-input joins,
  error places, cycles within bounds).

Compilation is pure and total over its input: no registry lookup, no pinning
(pinning stays a server save-time act, as today), no I/O. `compile` does not
call `validate_template`; callers compose them, and tests do.

### 2.4 Decompilation IR → DSL and round-trip contract

`decompile(name, &definition, &contracts) -> String` emits the explicit
`net { … }` form: params (type/required/default/description), bounds when
non-default, places (start/end/color/label), transitions (leaf form —
`raxor.agent_task` decompiles back to `agent_task(…)`,
`raxor.subworkflow` to `subworkflow …`, everything else `handler key@n(…)` —
plus label/guard/join/retry/timeout/delay/on_error/map/pin clauses and
contract clauses), arcs incl. read arcs, all in definition order.

Round-trip guarantees (tested, Wave 1):

1. `compile(decompile(name, def, contracts)) == (def, contracts)` for every
   definition expressible in DSL v1 — including the seeded
   `latest_file_first_row_definition`.
2. `compile(src)` then decompile then recompile is a fixed point
   (structured sugar lowers once; the net form is canonical).
3. Guard AST ↔ expression text is exact for the whole `Guard` enum
   (`AllOf→&&`, `AnyOf→||`, `Not→!`, `Exists`, `Eq/Neq/In/Gt/Lt`).

Unrepresentable parts are emitted as **labelled comments**, never dropped
silently: today that is `resource_policy` and per-transition `resources`
(emitted as `// unrepresentable in DSL v1: resources = {…json…}` above the
transition). Recompiling such text loses those fields — the comment says so,
and the round-trip test pins the behaviour. If LI wants resources in the DSL,
that is a small Wave 2 grammar addition, decided explicitly.

The decompiler deliberately does **not** try to re-fold a net into
seq/parallel/choice sugar. Folding is a research-y pretty-printer problem
(recognising fork/join pairs, choice merges) with many wrong answers;
canonical net form is diff-stable and honest. A future "structured view"
can be a UI fold over the net, not a text rewrite.

### 2.5 IR JSON schema (language-agnostic contract)

`schemas/raxor-workflow-ir.v1.schema.json` (JSON Schema draft 2020-12)
describes the envelope:

```json
{
  "schema_version": "raxor.workflow-ir.v1",
  "name": "commentary_episode",
  "definition": { "schema_version": "raxor.workflow-template.v1", "params": […],
                  "places": […], "transitions": […], "arcs": […], "bounds": {…} },
  "contracts": [
    { "transition": "review",
      "requires": {"op":"exists","path":"/tokens/after_extract/claims"},
      "ensures":  {"op":"eq","path":"/output/tier","value":"tier2_llm"},
      "effects": ["external_non_idempotent"] }
  ]
}
```

Contract expressions serialise as the same discriminated AST shape as
`Guard` (`op` tag), extended with the `/output/…` root for `ensures`. This
JSON is the contract between producers (DSL compiler, SDK builders, future
conversion emitter) and consumers (server publish path, analysis, editor
lint). It is versioned independently of the template schema so contracts can
evolve without breaking stored revisions. Canonicalisation + hashing reuse
`canonical_json`/`sha256_hex`; a compiled workflow's identity is
`(name, template_content_hash(definition), contracts_hash)`.

### 2.6 SDK builder stubs (Python/TS/Rust/Go concept)

The CORBA lesson (§10) says: if the DSL were the only authoring surface, it
would become the bottleneck. So every language gets a **builder** that emits
the same IR JSON, and the DSL is merely the most reviewable builder.

- **Python (Wave 1, shipped):** `sdk/python/raxor_workflow.py` — stdlib-only,
  `Workflow(name).param(...).step(key, handler, args=…, requires=…,
  ensures=…, effects=[…])` sequential builder plus explicit
  `.place()/.transition()/.arc()` net builder, `.to_ir()` / `.to_json()`.
  Contract expressions via small helpers (`exists("output.claims")`,
  `eq("output.tier", "tier2_llm")`, `all_of(...)`). A unittest
  (`sdk/python/test_raxor_workflow.py`) pins the emitted shape. This matters
  because NIP handlers are Python: a handler author can generate the
  workflow that calls their handlers without learning the DSL.
- **TypeScript (Wave 2):** `@raxor.ai/workflow` builder in the UI repo —
  same shapes, types generated/hand-mirrored from the JSON schema; used by
  the editor (§4) so UI edits and DSL edits converge on one IR value.
- **Rust (have, formalise Wave 2):** `TemplateDefinition` itself is the Rust
  builder; Wave 2 adds a thin fluent helper + `CompiledWorkflow` re-export
  so server/conversion code stops hand-assembling structs.
- **Go (stub concept only):** a `raxor/workflow` package mirroring the Python
  builder for goflow-adjacent users; build only if a real consumer appears.
  Listed so the schema is designed language-agnostically, not as a commitment.

All builders are **producers of data**: output still goes through
`validate_template_with_handlers`, R2 analysis, pinning, and publish gates.
No SDK gets a privileged path around grants.

### 2.7 Errors

`DslError { message, line, col }` (1-based), `Display` as
`line:col: message`. Lexer errors (unterminated string, stray character),
parser errors (expected X, found Y), and semantic errors (duplicate step key,
unknown effect atom, wrong path root, `else` without guard-expressible
whens, param default type mismatch) all carry position. No panics on user
input; fuzz-ish property tests (random byte soup, truncated programs) assert
`Err`, never unwind. Editor lint (§4) consumes the same error type via API.

---

## 3. Contracts: requires / ensures / effects

### 3.1 What a contract is here

A transition contract is the interface a leaf must satisfy for the skeleton
to be trustworthy, in the Rattle-style sense scoped honestly: **proof (static
checking) over the deterministic skeleton, evidence + runtime monitoring over
the leaves** (RSI-VISION point 4). Contracts are how a better claim-resolver
replaces a worse one without touching the skeleton, and how the publish gate
"no thesis claim without verified-tier evidence" becomes data.

```rust
pub struct TransitionContract {
    pub transition: String,
    pub requires: Option<ContractExpr>,   // over /params, /tokens/<place>
    pub ensures:  Option<ContractExpr>,   // over /output, /params
    pub effects:  Vec<String>,            // declared effect atoms
}
pub enum ContractExpr { Always, Exists{path}, Eq{..}, Neq{..}, In{..},
                        Gt{..}, Lt{..}, AllOf{args}, AnyOf{args}, Not{arg} }
```

`ContractExpr` intentionally mirrors `Guard`'s AST: one evaluator shape,
one schema shape, guard compilation is a root-check + clone. New operators
(e.g. `>=`, string prefix, cardinality) are added to both or neither, with
bounds (`MAX_GUARD_*`) applying to contracts too.

### 3.2 Static checking (compile/publish time)

- **Root discipline:** `requires` paths root at `params.`/`tokens.`;
  `ensures` at `output.`/`params.`. `tokens.<place>` must name an actual
  consuming input place of the transition (checked when the net is known —
  always true post-compile; the checker is a separate pure function so the
  editor can run it on drafts).
- **Guard projection:** guard-expressible `requires` also becomes the
  runtime `Guard`, so a violated precondition means the transition simply
  is not enabled (Petri semantics), not a crash. Non-expressible requires
  (none in v1 grammar — every expr is guard-shaped) would be monitor-only.
- **Effect consistency:** declared `effects` are cross-checked against the
  handler's registered `EffectClass` + `handler.toml` permissions at publish
  (Wave 3): declaring `pure` on an `external_non_idempotent` handler, or
  omitting `network` when `permissions.network = true`, is a publish-blocking
  finding (same under-declaration rule as R5 package manifests). In Wave 1
  the compiler only validates atom spelling; the cross-check needs the
  registry and belongs with the server publish path.
- **Skeleton analyses (R2, existing):** reachability, deadlock, guard
  satisfiability (choice branches), effect/dataflow (does a readonly claim
  hold transitively?). Contracts feed these: e.g. an `ensures` on the QA
  transition + `requires tokens.…qa_pass == true` on publish lets analysis
  prove publish is unreachable without QA — the demo's gate, as a theorem
  about the skeleton modulo leaf honesty.

### 3.3 What contracts are not

Not a proof kernel (§11). `ensures output.tier == "tier2_llm"` does not prove
the agent actually verified anything; it makes the claim explicit, monitorable
(§7), and attributable in provenance when violated. Precision of extraction
still needs a human-reviewed sample (L5); without it, feature rows are
labelled unmeasured (demo doc §3, non-goals).

---

## 4. Editor: CodeMirror Lezer grammar + diagram sync

Existing state: CodeMirror 6 in `@raxor.ai/ui`, JSON/script editors in the
workflow editor, diagram-centric layout (tiny toolbar, collapsible side
panel, conversion readonly in main diagram + right inspector). The DSL editor
is a **second view of the same IR value**, beside the diagram — not a
replacement for it, and not a busy third pane by default (LI's UI rules:
diagram-centric, grouped ribbon, popup dialogs over left panels).

Wave 2 deliverables:

1. **Lezer grammar** for the DSL (`packages/raxor-ui/src/workflow/dsl.grammar`
   or hand-written `StreamLanguage` first if Lezer codegen friction appears —
   decide by spike, record in ADR): keywords, handler keys, strings, contract
   clauses, comments. Highlighting via existing theme variables (light/dark),
   no hard-coded palette.
2. **Completion:** handler keys from `GET /api/v1/workflow-handlers`
   (builtin + current script handlers, with namespace grouping
   `ai.raxor.nip.*`), param names in `params.…`, place keys in `tokens.…`,
   effect atoms, clause keywords after a leaf. Completion source is the
   registry the publish path will pin against — never a stale static list.
3. **Hover:** handler spec summary (description, effect class, input/output
   schema titles, pin version/commit), param type/default, contract meaning.
   Hover data comes from the same handler-detail endpoint the inspector uses.
4. **Lint:** server-side `POST /api/v1/workflows/dsl/check` (owner-scoped,
   workflow-flag gated like the rest) running lexer/parser/compiler +
   `validate_template_with_handlers` (dry, no save) + R2 analysis; returns
   diagnostics `{line, col, severity, message, code}` mapped to CodeMirror
   lint markers. Client never re-implements validation in TS — one validator,
   in Rust, or the two will drift (the export-redaction recurrence lesson).
5. **Editor ↔ diagram sync:** the diagram and the text both render
   `CompiledWorkflow`. Text edit → check → IR → diagram re-render with the
   edited transition highlighted; diagram selection → text scrolls to and
   highlights the step/transition clause (source map: compiler emits
   `transition_key -> (line, col)` spans, Wave 2 compiler addition).
   Diagram structural edits (add/remove transition) re-emit canonical net
   DSL (§2.4) — labelled in UI as "structured sugar will be normalised",
   with undo. No silent lossy sync in either direction: unrepresentable
   fields (§2.4) surface as a banner, not a disappearance.
6. **Save path:** DSL text is stored as a draft artifact beside the template
   revision (provenance: source hash + compiler version); publish compiles,
   pins handlers, validates, analyses — identical gates to JSON-authored
   templates. `/r` autocomplete and run view are unchanged.

Evidence: V = JS unit tests for grammar/completion mapping, Playwright
(type DSL → diagram updates → lint error shows → fix → save draft) against
fake handlers. L7 = LI's eyes on Mac at his widths (ribbon/editor/chat-run
neatness) before anyone calls it done. No new permissions surface.

---

## 5. Typed token lake (canonical storage)

### 5.1 Problem

Demo doc §1.1/§1.2: rehab-video-maker keeps sources/claims/entities in
`slides.json`/`source.json`/ledgers (re-derived every run); fina NIP has a
maintained model but every new feature costs schema+engine+UI, and its doc 65
admits claims are untyped free text with no entity/direction/horizon/novelty
and precision never measured. The token lake is the middle layer: **typed,
versioned, provenance-carrying domain tokens** that workflows produce/consume
and humans curate as diffs, without a bespoke product UI per feature.

### 5.2 Token types (color sets)

Place `color_set` names the token schema. Initial NIP family (JSON Schema per
color, stored in the lake, versioned):

| Color | Shape (essence) | Produced by |
|---|---|---|
| `Source` | `{source_id, kind: podcast\|news\|filing\|meeting, uri, title, published_at, known_at, content_hash, license/terms}` | fetch handlers |
| `TranscriptSpan` | `{source_id, span: [start,end], text, speaker?, asr_engine, asr_version}` | ASR handler |
| `Claim` | `{claim_id, entity_id?, direction, horizon, quote, span_ref, known_at, tier, extractor, extractor_version, confidence?}` | extract + review |
| `Entity` | `{entity_id, kind: company\|person\|topic, canonical_name, aliases[], ticker?, resolver_version}` | resolution handler |
| `FeatureRow` | `{entity_id, feature, window, as_of, value, absence_flags[], derivation: {workflow_revision, transition, input_hashes}}` | feature transitions |
| `Artifact` | `{artifact_id, kind: slides\|audio\|mp4\|cover\|qa_report, hash, path_ref, producer}` | render/QA handlers |

Principles (fina doc 65, enforced procedurally): immutable events, versioned
derivations, evidence before interpretation, precision over recall, absence
visible (a missing feature is a row with absence flags, not a missing row).

### 5.3 Tier guards

`tier ∈ {tier0_lexicon, tier1_onnx, tier2_llm, human_verified}` on `Claim`
(and inherited by `FeatureRow` derivations). Rules:

- A transition consuming claims for thesis/publish **must** declare
  `requires tokens.<place>.tier in ["tier2_llm","human_verified"]` (or the
  lake query equivalent, §5.4); analysis flags a publish-reachable transition
  whose claim input has no tier guard (Wave 3 lint, error severity).
- Tier is **only ever raised by a named transition** (review agent_task or
  human approval) that records provenance (who/what, when, evidence span).
  No handler may emit a higher tier than its input without that transition
  type — enforced by contract monitoring (§7), audited in provenance.
- Fast-glance rows remain queryable for triage (sweep → triage → LLM deep
  dive → `record_llm_review` → thesis on `llm_verified_only`, the
  fina-scraper journey) — the lake supports the journey, it does not collapse
  the tiers.

### 5.4 Storage and query

Canonical storage in the existing lake (`$RAXOR_LAKE_DIR`), SQLite default /
Postgres by construction (same dual-migration discipline as profiles; L6 for
live PG evidence). Tables: `tokens(id, color, schema_version, payload_json,
content_hash, known_at, as_of, tier, producer_run, producer_transition,
created_at)`, `token_links(from_id, to_id, rel)` (claim→span→source,
feature→claims), `color_schemas(color, version, schema_json)`. Payloads are
validated against the color schema on write (JSON-Schema subset, same
validator family as handler schemas). Tokens are append-only; correction =
new token + `supersedes` link. Human curation = reviewing diffs in the
inspector over these rows (claim list, entity links, source registry as
workflow params/variables), each edit a new versioned token with human
provenance — maintainable without a domain product UI (§2.3 of demo doc:
process UI bought once, domain surfaces thin views over artifacts).

Query surface (MCP tools + API, owner-scoped): `lake_query(color, filters,
as_of)` with point-in-time semantics (`known_at <= as_of` always applied,
reconstruction-labelled rows excluded unless explicitly requested),
`lake_put` (handler/agent transitions only, contract-checked),
`lake_lineage(token_id)`. No raw SQL exposure to agents.

### 5.5 Export: Parquet / Qlib

- **Parquet export** of `FeatureRow` (+ claim aggregates) partitioned by
  `as_of` date, schema = color schema flattened, with a manifest
  `{export_id, as_of, tier_filter, workflow_revisions, row_count, hash}`.
  Export is best-effort redacted (§0.5): source text/quotes excluded by
  default, included only on explicit flag with the redaction caveat shown.
- **Qlib export**: feature frame in Qlib's expected layout
  (`datetime, instrument, $narr_*` fields, family `narr`) for the
  fina-builder ablation (A: TA+macro vs B: +`$narr_*` tier2_llm,
  out-of-sample, T-1 stamping America/New_York-anchored). The lake does not
  run backtests; it emits point-in-time-honest features and the ablation
  workflow (§8 Phase 3) consumes them. `could_not_run` stays first-class.
- Exports are artifacts with provenance, pinned like handler entries: an
  ablation result names the exact export hash it ran on.

Evidence: V = schema validation, tier-guard lint, as_of query tests on
fixtures, Parquet round-trip read-back. L5 = LI's real claim corpus +
human-reviewed precision sample. L6 = live Postgres. X = none (local files).

---

## 6. Handler registry: `haymant/raxor-nip-handlers`, namespace `ai.raxor.nip.*`

### 6.1 Registration (no push without LI approval)

The repo exists (LI created it). RAXOR side, using existing machinery only
(HANDLER-REGISTRY.md): `POST /api/v1/handler-repos {source:
"https://github.com/haymant/raxor-nip-handlers", branch: "main"}` clones to
lake cache, discovers/validates at candidate commit, parks as
`pending_review` with a diff — **never auto-activates**. LI reviews the diff
(source visible in handler detail) and confirms; templates then pin exact
entries (`registry_id, version, commit_sha, source_hash`). Syncs likewise
park pending. Archival retains pinned execution.

Namespace mapping: handler key segments join with `.`, hyphens→underscores;
`handlers/ai.raxor/nip/extract-claims/` → `ai.raxor.nip.extract_claims`
(namespace `ai.raxor.nip`). Seed layout mirrors `examples/handler-registry/`.

### 6.2 Seed handlers (local seed only in this plan's waves)

Seed = Python handlers wrapping existing rehab-video-maker / fina
capabilities behind the stdin/JSON envelope contract
(`{input, args, params, inputs, context}` → single JSON value on stdout,
schema-validated both ways). Each seed handler is a **thin wrapper**: it calls
the existing script/tool (path via args/params, never vendored copies of
skill prose), declares honest `effect_class`/`permissions` in `handler.toml`,
and ships `test_input.json`/`test_output.json` fixtures. Proposed seed set
(demo skeleton order):

| Handler | Wraps | Effect | Permissions |
|---|---|---|---|
| `ai.raxor.nip.preflight` | video-preflight ledger check | local_idempotent | workspace read |
| `ai.raxor.nip.fetch_transcript` | authenticated fetch / ASR worker | external_non_idempotent | network, workspace write |
| `ai.raxor.nip.asr` | ASR (local engine) | local_idempotent | workspace read/write, gpu declared in effects |
| `ai.raxor.nip.extract_claims` | fina extraction (tier0/1 fast glance) | pure (over input token) | none |
| `ai.raxor.nip.resolve_entities` | gazetteer/fuzzy resolution | pure | none |
| `ai.raxor.nip.make_beats` | slides.json beat builder | pure | none |
| `ai.raxor.nip.visual_plan` | LinkZag scene selection data prep | pure | none |
| `ai.raxor.nip.tts` | Chatterbox/Qwen3/edge-tts (engine = arg) | local_idempotent | workspace write, gpu |
| `ai.raxor.nip.render` | ffmpeg stitch / deterministic slideshow | local_idempotent | workspace write |
| `ai.raxor.nip.make_cover` | podcast-cover-agent art prep | local_idempotent | workspace write, network if engine needs it |
| `ai.raxor.nip.qa_check` | audio levels, caption timing, disclosure present | pure | workspace read |
| `ai.raxor.nip.publish_pack` | YouTube pack prep (**not** upload) | local_idempotent | workspace write |
| `ai.raxor.nip.entity_features` | point-in-time feature aggregation | pure | none (lake via input tokens) |

Judgement stages (selection, claim review, script writing, visual planning
decisions) stay `agent_task` transitions with contracts — not handlers.
Upload (YouTube OAuth = X; WeChat Playwright + QR = manual/approval-gated)
is **not** a seed handler; publish-pack prepares, human publishes.

### 6.3 Procedure and approval points

1. Wave 5 (VM): author seed handlers + fixtures in a **local** checkout /
   local registry draft (`POST /handler-repos/drafts`), run handler tests +
   a fake-handler demo workflow end-to-end on VM. No push, no remote
   mutation. Report diff for LI review.
2. LI reviews; **LI approves push** (explicit, per standing rule: tell LI in
   advance when approval/commit/push is needed). Push via the existing
   confirmed-push endpoint or LI's own git — never force, never automatic.
3. Register repo in RAXOR (§6.1), LI confirms pending diff, pin in demo
   template revision.
4. Real-engine evidence (ASR/TTS/ComfyUI/ffmpeg on Mac, GPU) is L3/L4/L5 —
   VM fixtures prove contract shape only, and say so.

---

## 7. Contract runtime monitoring

Static checking (§3.2) cannot make an agent_task or a network handler honest.
Runtime monitoring closes the loop, in the executor (server), reusing
existing ledgers (effects/leases, approvals, provenance anchors like
`_script_handler`):

- **Pre-check:** before dispatch, evaluate `requires` against params + input
  tokens (same `EvalContext` shape; `Guard` projection already gates
  enablement — monitoring records the evaluation, including which clause
  failed, instead of a silent not-enabled).
- **Post-check:** after handler/agent output and output mappings, evaluate
  `ensures` against `/output`. Violation = typed failure
  `contract_violation` (non-retryable by default; retryable only if the
  transition retry spec + handler `retryable_error_classes` both allow),
  routed via `error_place` if declared, else run failure with the violated
  clause in the event. **Never** silently pass a violated ensures into the
  next place — that is the tier-laundering path.
- **Effect audit:** observed effects (approval requests, workspace writes,
  network under sandbox policy, package grant checks) are compared with
  declared `effects`; undeclared observed effect = violation event +
  publish-time finding against that revision (feeds R3 outcome feedback /
  repair signals). Under `RAXOR_SANDBOX_BACKEND=none` observation is partial
  (declared-not-enforced, HANDLER-REGISTRY honest limits) and the audit
  record says which backend observed it. Enforcement evidence inherits the
  R4 L4 escape gate.
- **Provenance:** every check (pass/fail, clause, input/output hashes) is an
  event on the run, visible in the inspector and the Petri projection
  (readonly provenance append; contract check is not a state-changing write
  to conversation context). Dry-run equivalence (autonomous conversion)
  includes contract outcomes: a conversion whose deterministic stages
  violate ensures on pinned input does not publish.
- **Cost discipline:** contract evaluation is pure AST walking over bounded
  JSON (guard bounds apply); no LLM judge in the monitor. Fuzzy judgement
  stays in conversion/dry-run, labelled as such.

Evidence: V = executor tests with fake handlers/agent (violation routing,
tier-laundering attempt blocked, audit event shape). L3 = real-model
agent_task ensures behaviour. L4 = sandbox-observed effects on Mac.

---

## 8. Demo phases (from RSI-DEMO-COMMENTARY §3, mapped to waves)

- **Phase 0 — one chat history (LI, Mac; L3/L5).** One real commentary
  episode conversationally in RAXOR, skills available as tools/handlers,
  artifacts pinned (source, transcript hash, slides, audio, MP4 hash, QA).
  Publish pack prepared; upload only with LI approval; WeChat manual.
  *Wave dependency: none beyond current build; seed handlers (§6) make it
  cleaner but are not a prerequisite.*
- **Phase 1 — conversion (VM-verifiable, fake handlers).** Convert the
  prompt unit → workflow proposal (skeleton ≈ 12–15 transitions), DSL text
  shown beside diagram (Wave 2), static analysis gate (publish unreachable
  without QA-pass + approval guard), autonomous dry-run on pinned Phase-0
  input (deterministic exact, agent fuzzy-judged, mocked upload blocks
  autonomous publish), publish revision 1 with equivalence evidence.
- **Phase 2 — reuse + enhancement (the RSI claim).**
  `/r[commentary](topic=…, style=…, tone=…)` second episode; measure human
  interventions / failures / time vs Phase 0. One deliberate feature change
  (new TTS engine or claim-scorecard slide) as enhancement proposal →
  dry-run on pinned beats → revision 2, zero UI code. Mining shows one
  repeated manual pattern proposed as a handler.
- **Phase 3 — feature slice (fina-facing, optional).**
  `extract_claims` typed + `entity_features` emitting point-in-time
  `FeatureRow`s into the token lake (§5); Parquet/Qlib export; ablation stub
  or honest `could_not_run`. Demo value = contract + tier gate, not a signal
  claim.

Success criteria: demo doc §3 verbatim (compression ≤ ~15 transitions,
deterministic exactness, fewer interventions, feature-as-revision, publish
gates held). Non-goals: demo doc §3 verbatim (no autonomous WeChat, quality
is model/engine quality, DSL optional).

---

## 9. Wave breakdown, gates, evidence split

Waves are gated, not dated. A wave starts only when its gate inputs exist;
a wave is **VM-green / awaiting LI evidence** until its L/X items are pasted
back per TEST-PROFILE format. Nothing below is claimed green by this plan.

| Wave | Scope | Gate to start | V evidence (VM) | L/X evidence | Status |
|---|---|---|---|---|---|
| **0** | This plan (`docs/RSI-PLAN.md`) | LI direction (2026-12-27) | doc review vs actual types | LI reads/approves direction | **this wave** |
| **1** | DSL v1 core: lexer/parser/compiler/decompiler, contracts sidecar, IR JSON schema, Python SDK stub (§2) | Wave 0 | `cargo test -p raxor-workflow` round-trip/error tests, clippy, Python unittest | L7 only if LI eyeballs syntax (optional) | **this wave** |
| 2 | Editor: highlighting, completion/hover/lint API, diagram sync, source spans (§4) | Wave 1 | JS unit + Playwright prefill→error→fix→diagram+sync; server API tests | **L7** Mac UX widths | VM-green / awaiting LI evidence (StreamLanguage, not Lezer; TS builder stub deferred) |
| 3 | Contracts in publish path: effect cross-check vs registry, tier-guard lint, runtime monitoring (§3.2, §7), `$param` resolution, contracts-in-schema decision | Wave 1; server executor change review | executor/API tests, violation routing, dry-run contract gate | L3 real-model ensures; L4 sandbox-observed effects | VM-green / awaiting LI evidence (contracts stay revision sidecar, not in template schema; see record below) |
| 4 | Sub-workflow dispatch (`raxor.subworkflow` handler: pinned revision invocation or publish-time inlining — decide in ADR) | Wave 3 | nested run tests, bounds/depth, cancellation | L5 real nested demo workflow | VM-green / awaiting LI evidence (pinned-revision invocation; delivered together with token lake below) |
| 5 | NIP seed handlers local (§6.2) + fixtures + fake-handler demo workflow | Wave 1 (DSL demo skeleton); LI scope OK | handler fixture tests, demo workflow dry-run | **LI push approval**, then repo registration confirm; L3/L4/L5 real engines on Mac | VM-green / awaiting LI evidence (local seed only, not pushed; see record at end) |
| 6 | Token lake (§5): color schemas, append-only store, tier guards, query MCP/API, Parquet/Qlib export | Wave 3 (tier lint), Wave 5 (producers) | schema/as_of/export round-trip tests | L5 real corpus + precision sample; L6 live Postgres | VM-green / awaiting LI evidence (delivered as Wave 4 second half; JSONL/CSV/Qlib, parquet labelled not produced; MCP tool surface deferred, API + workflow handlers instead) |
| 7 | Demo execution Phases 0–3 (§8) | Waves 2,3,5 (+6 for Phase 3) | Phase 1 conversion/dry-run on pinned fixtures | **L3/L5** Phase 0 + Phase 2 second episode; X for YouTube OAuth if upload demoed | not built |
| R-track | Existing RSI R1–R7 gates unchanged (R4 L4 escape, R5 X6 custody, R3/R7 L5) | — | as TEST-PROFILE | as TEST-PROFILE | VM-green / awaiting LI evidence |

Ordering notes: Wave 2 before 5 so LI can read/edit the demo skeleton as text
before handlers exist; Wave 3 before 6 so tier guards are enforceable when
the lake lands; Wave 7 Phase 0 can run any time LI chooses (it needs only
the current build + his Mac), and its trace is more valuable the earlier it
exists. Parallelisable: 2 ∥ 5 (different surfaces), 4 ∥ 6 after 3.

Per-wave reporting rule (standing): exact test counts + commit, failures and
flakes named, producer exercised (not just surface), unproven parts named,
VERIFY.md section added for every L item, no green claim without LI evidence.

---

## 10. Risks

- **CORBA lesson — DSL optional, IR is the contract.** CORBA died of
  IDL-as-gatekeeper: every consumer forced through one language, generated
  stubs, versioning pain. Mitigation is structural: IR JSON (§2.5) is the
  only contract; DSL, Python/TS/Rust/Go builders (§2.6), diagram editor, and
  conversion compiler are interchangeable producers; stored revisions never
  require the DSL to read or run; decompiler exists so IR authored elsewhere
  is still reviewable as text. If the DSL proves unloved, deleting it loses
  an authoring surface, not the system. Conversely, DSL syntax changes are
  cheap exactly because nothing stored depends on them (draft source hash is
  provenance, not identity).
- **DSL scope creep into a programming language.** Loops/functions/expressions
  will be requested. Defence: §2.1 non-purpose + grammar stays composition +
  contracts; computation → handler, judgement → agent_task, iteration →
  bounded dynamic expansion (existing overlay machinery) or a handler.
  Each grammar addition needs a demo-shaped justification.
- **Contract theatre.** Declared effects/ensures nobody checks are worse
  than none (false assurance, R5 manifest lesson). Defence: Wave 3 wires
  cross-check + monitoring before the demo relies on contracts; until then
  docs/tests label contracts as compile-time-checked declarations only.
- **Tier laundering.** A handler/agent emitting `tier2_llm` without review
  silently poisons thesis/feature paths. Defence: §5.3 raise-only-by-named-
  transition + §7 post-check + provenance audit; precision sample (L5)
  measures what contracts cannot.
- **Equivalence gaming / judge overfit** (RSI-VISION): held-out variants,
  exact checks where deterministic, inconclusive ≠ pass, human publish for
  side-effecting. Unchanged.
- **Sandbox escape multiplies with registry/marketplace** (R4/R5): seed
  handlers are LI's own, but registration UX must not normalise confirming
  unreviewed diffs. L4 escape gate remains prerequisite for third-party
  installs; default backend `none` limits stated wherever handlers run.
- **Token-lake schema ossification** (NIP 10× cost in new clothes): color
  schemas versioned, payload JSON, new feature = new transition + schema
  version, not migration of history; absence visible instead of backfill.
- **Editor/diagram drift:** two views, one IR value, server-side single
  validator (§4.4); sync loss labelled, never silent.
- **Demo overclaim:** "one chat, fully autonomous publish" is explicitly not
  the claim (§8). Phase gates and intervention counts are the evidence.
- **Provenance/redaction on new surfaces:** DSL drafts, IR export, lake
  export, seed repo each checked against export-redaction flaw class;
  secret_ref only, never plaintext, in DSL/IR/lake/fixtures.

## 11. Honest non-goals

- **No proof kernel.** No rattle-style verified language, no theorem proving
  over agent_task leaves, no claim that `ensures` is proven. Static analysis
  covers the deterministic skeleton (reachability, deadlock, guard
  satisfiability, effect dataflow, bounded marking exploration); leaves are
  opaque transitions with contracts, monitored at runtime. Colored-net
  state-space exploration stays bounded-net only; unbounded/agent transitions
  make full verification undecidable in general.
- No general-purpose DSL (§2.1), no DSL-only authoring (§10), no re-folding
  decompiler (§2.4).
- No autonomous publishing (YouTube needs LI OAuth/X; WeChat approval-gated
  manual), no replacement of ASR/TTS/ComfyUI/ffmpeg/LinkZag/NIP extraction —
  RAXOR wraps them as handlers.
- No domain product UI generation (claim grids, storyboard editors remain
  thin views / service workflows); process UI is what RAXOR buys once.
- No signal/alpha claim from narrative features; ablation verdicts,
  including `could_not_run`, are the output.
- No central marketplace hosting (X7 only if ever wanted; federated R7
  suffices), no auto-install/auto-update, no auto-push to handler repos.
- No claim that VM fixtures prove Mac/engine/model behaviour (L3/L4/L5/L7),
  Postgres parity (L6), or sandbox enforcement (L4).

## 12. Wave 0+1 implementation record

Filled in by the implementing change; kept factual, counts exact.

- Wave 0: this document.
- Wave 1: `crates/raxor-workflow/src/dsl.rs` (lexer, recursive-descent
  parser, compiler to `TemplateDefinition` + contracts, decompiler,
  round-trip + error tests), `schemas/raxor-workflow-ir.v1.schema.json`,
  `sdk/python/raxor_workflow.py` + unittest. `pub mod dsl;` in
  `crates/raxor-workflow/src/lib.rs`. No server/UI wiring (Wave 2/3), no
  push, local commits only.
- Known Wave-1 gaps (labelled in code/tests): `subworkflow` compiles to
  unregistered `raxor.subworkflow` (Wave 4); `$param` arg placeholders not
  resolved by executor (Wave 3); `resources`/`resource_policy`
  decompile as labelled comments; effects cross-check vs registry not yet
  wired (Wave 3); contracts are declarations + guard projection, runtime
  monitoring is Wave 3.

### Wave 2 implementation record (2026-12-27, VM-green / awaiting LI evidence)

- Server (`crates/raxor-server/src/dsl_api.rs`, OpenAPI documented):
  `POST /api/v1/workflows/dsl/check` {source} → parse+compile+
  validate (builtin + owner's current script handlers, unambiguous
  auto-pin on a copy) + R2 analysis; diagnostics
  `{line,col,severity,code,message,transitions?,places?,path?}`
  mapped to transition source spans, validation/analysis duplicates
  deduped; returns name/definition/contracts/source_spans/analysis.
  `POST /api/v1/workflows/dsl/decompile` {name,definition,contracts?}
  → canonical net-form source + `lossy[]` (resources,
  resource_policy, non-identifier name). Owner-scoped,
  workflow-flag gated, nothing saved; publish path unchanged.
- UI (`packages/raxor-ui/src/workflowDsl.tsx` + workflow dialog
  Diagram|Split|DSL toggle): prefill from decompiled draft,
  **StreamLanguage highlighting (not a Lezer grammar — no Lezer
  codegen/deps added; labelled in UI)**, completion (registry
  handler keys, effect atoms, `params.`/`tokens.`, contract roots,
  clause/structure keywords) via the languageData facet, hover
  (handler spec/pin summary, keyword/contract docs, params),
  inline lint (underline + gutter marker + clickable diagnostic
  list) from the server check, editor↔diagram sync via source
  spans (cursor step selects node; node click highlights/scrolls
  step line), compiled definition previews on the diagram.
  Lossy/stale sync labelled: diagram edits mark DSL stale (edits
  checked, not applied; explicit Reload-normalises-to-net or
  Apply-DSL), decompile lossy banner, contracts banner (publish
  stores guard projection only until Wave 3). Opening the panel
  does not dirty/rename the draft. Proposal mode closes DSL.
- Grammar fix found by the Playwright prefill: literal string
  mappings were ambiguous with from-pointers (`map "/kind" <-
  "demo"` recompiled as an invalid pointer). Decompiler now emits
  `map "/kind" <- literal "demo"`; parser accepts the `literal`
  keyword and reads bare non-pointer strings as literals.
- Evidence (V): server API tests
  `crates/raxor-server/tests/workflow_dsl.rs`, DSL unit tests in
  `dsl.rs`, UI unit tests `workflowDsl.test.ts`, Playwright
  `e2e/browser/workflow-dsl.spec.ts` (prefill highlighted → unknown
  handler diagnostic → fix → diagram updates → both sync
  directions; screenshot artifact). L7 (LI Mac widths/UX) still
  owed; nothing claimed green.
- Deferred/gaps: Lezer grammar (StreamLanguage instead); TS
  builder stub (§2.6) not built; DSL draft persistence/provenance
  (§4.6) not built — publish still stores template revision only,
  contracts not persisted (Wave 3); split view at narrow widths
  squeezes the diagram (collapse inspector or use DSL/Diagram
  view) — L7 to judge.

### Wave 3 implementation record (2026-12-27, VM-green / awaiting LI evidence)

- **Contracts-in-schema decision: sidecar stays.** No contracts
  field inside `TemplateDefinition`/`raxor.workflow-template.v1`;
  migration `0027_workflow_contracts` (sqlite+postgres identical)
  adds `contracts_json`/`contracts_hash`/`dsl_source` to
  `workflow_template_revisions`. Pre-Wave-3 revisions default to
  `[]`. Identity = `(content_hash, contracts_hash)`.
- Pure core `crates/raxor-workflow/src/contracts.rs`:
  `eval_contract` (failed-clause reporting), `$param` placeholder
  resolution (recursive, exact-one-key, missing param = typed
  validation failure, `secret_ref` params refused substitution),
  `validate_contracts` (root/input-place discipline, effect
  under-declaration vs builtin/script registry incl.
  network/workspace permissions = error, over-declaration =
  warning, tier-guard lint: publish/thesis transition consuming
  `Claim`-colored tokens needs `requires tier in
  [tier2_llm,human_verified]` unless it is the review raiser),
  `audit_effects`.
- Publish path: JSON create/revision accept `contracts`;
  `POST /api/v1/workflows/dsl/publish` {source, template_id?,
  name?, publish?} compiles then runs identical gates
  (validation+auto-pin, R2 analysis, contract gate) and stores
  contracts + DSL source; draft-revision publish re-checks
  stored contracts against the current registry. DSL check now
  also emits contract findings as span-mapped diagnostics. UI:
  DSL-edited non-stale drafts publish via the DSL endpoint
  (notice names contract count/hash); decompile prefill carries
  stored contracts; contracts banner updated.
- Executor (`execute_handler`): `$param` resolved in args +
  mapping literals before every dispatch path (builtin, script
  merge, agent_task, dry-run gate); `requires` pre-check and
  `ensures` post-check (over mapped output) emit
  `ContractChecked` (hashes, failed clause) and on failure
  `ContractViolation` + typed `contract_violation` failure
  routed via existing `error_place`/failed-token path,
  non-retryable unless the handler spec lists
  `contract_violation` (script handlers: never auto-retry,
  labelled). Effect audit emits `ContractEffectAudit`
  (declared/observed/undeclared, sandbox backend +
  partial-observation label under backend `none`); declared
  `pure` but observed non-pure is a violation, other undeclared
  atoms (e.g. `approval`) audit-only. Dry-run mocked outputs are
  ensures-checked too (mock that violates ensures fails the dry
  run visibly).
- Evidence (V): `contracts.rs` unit tests,
  `crates/raxor-server/tests/workflow_contracts.rs` (DSL publish
  persists + monitored run + `$param`; ensures violation →
  error_place, tier-laundering blocked; requires pre-check
  without guard projection; publish gates + check diagnostic),
  Playwright `workflow-dsl.spec.ts` extended with UI publish.
  L3 (real-model agent_task ensures) / L4 (sandbox-observed
  effects) / L7 owed; nothing claimed green.
- Gaps: observed effects are class atom + approval anchor +
  registered script permissions only — no OS-level observation
  under backend `none` (record says so); conversion/autonomous
  publish does not yet emit contracts (dry-run ensures check
  applies when contracts exist); package export/import does not
  carry contracts yet.

### Wave 4 implementation record (2026-12-27, VM-green / awaiting LI evidence)

Delivered as one wave: sub-workflow dispatch (plan Wave 4) +
typed token lake (plan Wave 6, pulled forward per LI direction).

- **Sub-workflow**: `raxor.subworkflow` registered
  (external_non_idempotent, server-dispatched). Decision:
  pinned-revision invocation, not publish-time inlining — child
  template resolved by name (owner copy preferred, ambiguous
  duplicates error) or `template_id` (+ optional
  `template_revision_id`) at dispatch, created through the
  identical `create_run_inner` path with deterministic
  idempotency key (parent retry reattaches), recorded via
  `parent_run_id`/`parent_transition_execution_id`/
  `subworkflow_depth` (migration 0028), `SubworkflowDispatched`
  event, `_subworkflow` output anchor. Child params from args /
  `args.params`, filled from input token + parent params.
  Output = active end-place token payload(s). Bounds: depth
  ≤ 4, ancestor-template cycle rejected
  (`subworkflow_cycle`), transition `timeout_ms` caps wait
  (default 30 min, child left running on timeout, labelled).
  Child failure = `subworkflow_failed` routed via error_place;
  child needs-reconciliation parks parent
  (`unknown_external_effect`); parent cancel propagates to
  child (poll + cancel-endpoint propagation). DSL
  `subworkflow name(args)` now executes.
- **Token lake**: pure core `raxor-workflow/src/token_lake.rs`
  (color schemas Source/TranscriptSpan/Claim/Entity/FeatureRow/
  Artifact v1, payload validation, tier guards, export
  rendering), storage/API `raxor-server/src/token_lake.rs`,
  migration `0028_token_lake_subworkflow` (sqlite+postgres;
  append-only enforced by DB triggers, dialect-specific trigger
  mechanism only). Tables `lake_color_schemas`, `lake_tokens`,
  `lake_token_links`, `lake_exports`. API:
  `GET /token-lake/colors`, `POST|GET /token-lake/tokens`
  (`color/as_of/tier/entity_id/include_reconstructed/limit`;
  `known_at <= as_of` always, reconstructed excluded from as_of
  unless requested), `GET /token-lake/tokens/{id}` +
  `/lineage` (bounded BFS), `POST /token-lake/export`.
  Tier guards: verified-tier Claim only from review transition
  or human; supersedes raise needs named `tier_raise_by`;
  FeatureRow tier ≤ min linked claim tier. API cannot forge
  `review_transition` provenance. Producers:
  `raxor.lake_put` (local_idempotent; review kind only when
  contract ensures verified tier or transition named review) and
  `raxor.lake_query` (pure) workflow handlers — the panel is fed
  by real transitions. Minimal UI panel in the workflow
  inspector (color/as_of query, token list with tier/producer,
  export buttons + manifest).
- **Export**: JSONL/CSV + Qlib narr frame
  (`datetime,instrument,$narr_*`, absence notes), manifest
  `{export_id, format_label, as_of, tier_filter, row_count,
  content_hash, workflow_revisions, redaction}` stored in
  `lake_exports`. **Parquet is not produced** (no parquet
  dependency; labelled in manifest + API error). Text fields
  (quote/text/transcript/body/title) excluded unless
  `include_text`; redaction best-effort, never proven clean.
- Evidence (V): `token_lake.rs` units,
  `workflow_token_lake.rs` server tests (schema/tier/as_of/
  reconstructed/lineage/append-only triggers, export
  jsonl/qlib/manifest/parquet-refusal, lake handlers from a DSL
  workflow, subworkflow nested output/cycle/child-failure/
  depth-cap/cancel-propagation), UI unit tests
  `tokenLake.test.ts`, Playwright `token-lake.spec.ts`.
  L5 (real corpus/precision, nested demo), L6 (live Postgres),
  L7 owed; nothing claimed green.
- Gaps: no MCP `lake_query` tool (direct-LLM builtin tools have
  no owner/AppState context; agents reach the lake via
  `raxor.lake_query` transitions or API — labelled, not hidden);
  export capped at 1000 rows; color-schema evolution is
  version-column only (no v2 yet); human curation UI is
  read/export only (writes via API/workflow).

### Wave 5 implementation record (2026-12-27, VM-green / awaiting LI evidence)

- **Local seed only, not pushed:** `~/workspace/raxor-nip-handlers-seed/`
  (git-init local, outside this repo) — 14 Python handlers under
  `handlers/ai/raxor/nip/<name>/` (`preflight`, `gather_sources`,
  `fetch_transcript`, `asr`, `extract_claims`, `resolve_entities`,
  `make_beats`, `visual_plan`, `tts`, `render`, `make_cover`, `qa_check`,
  `publish_pack`, `entity_features`), each `handler.toml` + `main.py` +
  `README.md` + exact `test_input.json`/`test_output.json` fixtures.
  Stdin envelope → stdout JSON; deterministic over provided input;
  absent engines return labelled stubs (`could_not_fetch`,
  `could_not_run`, `stub_no_engine`, `stub_no_render`, spec-only cover) —
  no fabricated audio/MP4/image/transcript. `extract_claims` is
  `tier0_lexicon` fast-glance only; `entity_features` consumes only
  `tier2_llm`/`human_verified` point-in-time claims else
  `could_not_derive`; `publish_pack` blocked unless `qa_pass`, never
  uploads. Declared effects/permissions match seed code.
- **In this repo:** `docs/NIP-HANDLERS.md` (seed table, registration
  procedure, approval points), `examples/nip-handler-repo.json`
  (registration payloads, remote-after-push + local-seed-for-review),
  `examples/dsl/commentary-episode-full.raxor` (all 14 handlers +
  agent_task select/review/script, parallel beats+cover, QA-gated
  publish choice).
- Evidence (V): seed `python3 -m unittest discover -s tests` (fixture
  exactness + honesty gates); `cargo test -p raxor-workflow` incl.
  `nip_demo_compiles_validates_with_fixture_handlers_and_round_trips`
  (compile + `validate_template_with_handlers` with fixture
  RegisteredHandlers/pins + decompile round-trip + publish contract);
  live local registration check vs throwaway-lake server (seed →
  `pending_review` 14 added → confirm → active/14 handlers; DSL check
  on full demo: info/warning diagnostics only). Playwright
  handler-registry spec not run (no playwright bin in VM checkout).
- **Not done / owed:** LI seed review → explicit push approval →
  push to `haymant/raxor-nip-handlers` → register in UI/API → confirm
  `pending_review` diff → pin in demo revision. L3 real-model
  agent_task stages, L4 sandbox-observed effects, L5 real
  fetch/ASR/TTS/render engines + episode + precision sample. Fixture
  validation proves shape only; nothing claimed green.
