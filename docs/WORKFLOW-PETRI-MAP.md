# Workflow / Petri-net feature map vs goflow

Date: 2026-12-24. Question from LI: are we using xyflow (no — hand-rolled
SVG; now switched), and are workflow features fully mapped
(guard/action/HITL/agent tasks, retry/timeout/error/logging) referring to
[tracodict/goflow](https://github.com/tracodict/goflow)?

## Scope constraint (LI, 2026-12-24)

> the mapping so far is for visualisation observability only, but with
> formal mapping of ai agent workflow features to petri net conceptual
> framework. dont bloat real execution engine

So the Petri layer is a **formal observability projection**, deliberately
not an execution engine. No guard evaluation, no firing from UI, no
retry/timeout enforcement in the net, no authored-net execution. Schema
fields added this pass are projection/view-model annotations derived from
existing run/approval/tool/session data. Verdicts below therefore read:
**formally mapped for observability** / **not applicable** (execution
feature we deliberately don't build) / **future** (only if an engine is
ever needed).

### Formal conceptual mapping

| Agent workflow feature | Petri concept |
|---|---|
| Run lifecycle state (input/running/waiting/done/failed/cancelled) | place (circle; start/end flagged, color set `run`) |
| Agent prompt execution, completion | transition, `action=agent` (rectangle, semantic) |
| Approval / elicitation gate | transition, `action=hitl`, assignee + guard annotation |
| Deterministic routing (fail/cancel) | transition, `action=auto` (dashed) |
| Tool call / subagent / message / LLM / retriever step | transition `action=tool|sub_workflow|message|llm|retriever` when projected |
| The run itself moving through states | token (colored: payload/provenance, timestamps, attempt) |
| State change / handoff | arc (IN consume / OUT produce, expression label) |
| Failure routing | error arc (red dashed) + `error_place` |
| Permission precondition, stop reason | guard annotation (displayed, never evaluated) |
| Retry policy, timeout, delay | observed attributes on transition (from run config/policy) |
| Join of parallel branches | join policy annotation (all/any/quorum/best-effort) |
| Enabled next step | enabled transition (computed from marking, outlined) |
| Event/audit history | workflow_events log (existing), not net execution |

## Honest baseline

RAXOR's net today is a **run projection**, not a general authoring model:
every ACP run projects onto `input → prompt → running → approval →
waiting_approval`, `running → complete → done`, `running → fail → failed`
(+ `cancelled` place). The canonical model/reducer in
`crates/raxor-workflow` is more general (join policies, fan-in/out,
leases/fencing, effect ledger), but the server does not yet execute
authored nets: semantic execution stays in the ACP agent, deterministic
transitions have an in-process worker + hosted handler that are not wired
into server execution. Diagram = xyflow (`@xyflow/react`, app-only dep in
`apps/raxor-ui`); `@raxor.ai/react` stays headless.

## Evidence

- goflow `lib/petri-types.ts` fetched live 2026-12-24: `TransitionType =
  Manual|Auto|Message|LLM|Tools|Retriever`; `TransitionData` has
  `guardExpression`, `transitionDelay`, `time{cron,delaySec}`,
  `manual{assignee,formSchema}`, `actionFunction(+Output)`,
  `message{channel}`, `subPage{enabled,id,cpnId,autoStart,
  propagateOnComplete,inputMapping,outputMapping}`, `llm{templateObj,
  retryOnError,maxRetries,retryIntervalSec,...}`, `tools[]`,
  `Retriever*`; `PlaceData{colorSet,tokens,tokenList,isStart,isEnd}`;
  `Token{id,data,createdAt,updatedAt,count}`; `PetriEdgeData{label,
  expression}`; nodes are xyflow `Node<PetriNodeData>`.
- goflow `components/petri/petri-client.ts` fetched live: marking
  (`/api/marking/get` → places→Token[]), enabled transitions
  (`/api/transitions/enabled`), fire (`/api/transitions/fire` with
  bindingIndex + formData), simulation step/steps, reset to initial
  marking, color-set update, validation. Firing/enabledness engine is an
  external Go service — not in that repo.
- Not fetched this pass: `workflow-conversion.ts`, `use-simulation.ts`,
  `go-petri-flow.json` (LI's summary taken as-is for arc IN/OUT
  serialization, initialMarking, firing layers/manual pause).

## Feature map

Verdicts: **mapped** = formally mapped for observability (schema annotation + UI),
**partial**, **missing/not-applicable** (execution feature, deliberately not built).

| Feature (goflow) | RAXOR before | Now | Verdict / action |
|---|---|---|---|
| Places = states, circles | `Place{id,name}` | + `color_set`, `is_start`, `is_end`; circle node, end marker | mapped |
| Color sets / typed tokens | token `payload: Value` untyped | `color_sets[]` on net, `color_set` on place, shown in bar/tooltip; no type checking | partial — defer enforcement. Q: do we need typed-token validation, or is payload+provenance enough? |
| Colored tokens w/ values+timestamps, multiplicity | token payload/attempt/parent; DB provenance+timestamps | + `created_at/updated_at`; tooltip card shows id/state/timestamps/payload; count badge | mapped (display); multiplicity = multiple tokens |
| Transitions = actions | `class: deterministic|semantic` only | + `action: agent|hitl|auto|tool|message|llm|manual|retriever|sub_workflow`, rectangle node w/ action label | mapped (schema+UI); execution of tool/message/llm/retriever kinds missing — defer |
| Agent tasks | semantic class, ACP executes | `action=agent` on prompt/complete, guard/timeout/retry shown | mapped as projection |
| HITL / manual | approval gate real (REST+interrupt), not in net schema | `action=hitl`, `assignee`, guard; approval transition in projection | mapped as projection; manual form schema defer |
| Guards | none | `guard: Option<String>` declarative, tooltip/detail; **not evaluated by reducer** | partial — defer expression engine. Q: guard language (CEL? Rhai? JSONLogic?) |
| Actions / scripts | deterministic handler stub | `description`; no actionFunction/script | missing — defer. Q: do deterministic transitions need user scripts, or Rust handlers only? |
| Delays / timers / cron | none | `delay_ms` schema+UI; no scheduler, no cron | partial — defer |
| Timeout | none (approval expiry exists server-side) | `timeout_ms` schema+UI (prompt 30m, approval 24h) | partial — enforcement defer |
| Retry / backoff | `max_attempts`, `retry_token`, `backoff_ms()` in reducer | + `retry{max_attempts,backoff_ms,retry_on_error}` schema+UI | mapped in model; server run retry not wired — partial |
| Error / compensation paths | `failed` place, failure policies (fail-fast/wait/continue) | + `error_place`, error arcs (red dashed), `fail` transition | mapped as projection; compensation actions defer |
| Arcs consume/produce, expressions IN/OUT | implicit inputs/outputs | explicit `arcs[]{from,to,expression,label,is_error}`, synthesized when absent; edge labels | mapped |
| IO mappings | payload merge on fan-in | `input_mapping/output_mapping` schema+UI; reducer still merges payloads | partial — defer mapping evaluation |
| Join semantics | all/any/quorum/best-effort (beyond goflow types) | unchanged, shown in detail | mapped |
| Hierarchical sub-workflows | subagents in chat, not in net | `action=sub_workflow` + `sub_workflow` id schema; no invocation/mapping execution | partial — defer. Q: sub-workflow = subagent session, or authored child net? |
| Enabledness | `enabled()` reducer | + `enabled_transitions()`; snapshot API returns `enabled_transitions` + `marking`; enabled nodes outlined + listed | mapped |
| Firing | `fire()` reducer, worker_step deterministic | unchanged; UI read-only (no fire button) | partial — defer UI firing/simulation. Q: should UI fire manual transitions, or is chat the only driver? |
| Simulation step/fast-forward/reset | none | none | missing — defer (needs authored nets first) |
| Initial marking | token seeded at `input` | unchanged; `is_start` marks it | mapped for projection |
| Logging / audit trail | `workflow_events` per run (AG-UI events), effect ledger | + reducer `audit[]` (bounded 500) per state change | partial — audit not persisted/exposed in snapshot yet |
| Validation | none | none | missing — defer |
| Authoring editor | none | none (diagram read-only, layered layout) | missing — defer. Q: author nets in UI, or code/YAML only? |
| Leases/fencing, idempotent effects | in crate (beyond goflow) | unchanged | mapped in model, not server-wired |

Counts: 24 features — 11 formally mapped for observability, 9 partial,
4 not-applicable/missing execution features (action scripts, simulation,
validation, authoring editor) — deliberately not built per scope constraint.

## What shipped this pass

1. **xyflow diagram** (`apps/raxor-ui/src/workflow.tsx`): custom place
   (circle, token dots + count, end marker) and transition (rectangle,
   semantic solid / deterministic dashed, status colors, enabled
   outline, action label) nodes; arcs as edges w/ arrowheads +
   expression labels, error arcs red dashed; hover tooltip cards
   (token id/state/timestamps/payload; transition
   guard/action/retry/timeout/HITL/agent/IO), click scrolls history to the mapped element + highlights;
   pan/zoom/fit/controls, minimap when expanded, dark/light; DAG mode
   retained. Layout = layered longest-path positions fed to xyflow
   (no dagre).
2. **Model extensions** (`crates/raxor-workflow`, backward-compatible
   serde defaults; old graph_json still parses — unit-tested): place
   color set/start/end, transition action kind/guard/description/
   delay/timeout/retry/error_place/IO mappings/sub_workflow/assignee,
   explicit arcs, net color_sets, token timestamps, reducer audit log,
   `enabled_transitions()`. Seeded projection net demonstrates them.
3. **Snapshot API**: `GET /workflows/{id}/snapshot` also returns
   `enabled_transitions` and `marking` (place → tokens w/ payload +
   timestamps), computed from graph + token rows. Projection DTO only;
   no engine semantics added (reducer unchanged except a read-only
   `enabled_transitions()` query).

## Projection vs engine (not faked)

Guard/delay/timeout/IO-mapping/sub-workflow fields are **declarative
schema + display** today. The reducer evaluates join/enabled/fire/retry/
cancel and logs audit; it does not evaluate guard expressions, enforce
timeouts/delays, apply IO mappings, invoke sub-workflows, or execute
tool/message/llm/retriever actions. The server moves one projection
token per run; it does not run the reducer over authored nets.


## CPN refinement: context enrichment, tool classes, HITL-as-guard (2026-12-24)

LI: "hitl to approve is like guard script, tool calls can be mapped to
edge functions or transition deps on whether the toolcalls are to
enrich/transform token or enrich context etc although i am not sure how
these intermediate context enrichment should be modelled in petri net.
does petri net ever allow?"

### Does Petri net allow modelling intermediate context enrichment? Yes — that is what Colored Petri Nets are for

Plain place/transition nets only count tokens; they cannot say *what* a
token carries. **Colored Petri Nets (CPN, Jensen)** extend them with
exactly the three mechanisms needed here:

1. **Token colors** — each place has a color set (a type); tokens carry
   values of that type. A conversation context is a token whose color is
   the context value (messages, retrieved chunks, file contents,
   provenance).
2. **Arc inscriptions / expressions** — arcs are labelled with
   expressions over variables; firing binds variables to the consumed
   token colors and computes the produced token colors. This is the
   formal home of "edge functions": an arc expression can transform the
   value flowing through it.
3. **Transition guards** — a boolean expression over the bound
   variables; the transition is enabled only for bindings that make the
   guard true. Guards + arc expressions together are where CPN puts
   conditional, data-dependent behaviour.

So intermediate enrichment is not an abuse of the formalism; a context
that grows step by step is a token whose color is rewritten by successive
transition firings, with arc expressions stating what each step adds.

### Options for modelling context enrichment, with tradeoffs

| Option | Mechanism | Tradeoff |
|---|---|---|
| (a) Token-color transformation | Transition consumes context token, produces enriched color | Simplest, fully classic CPN. History is lost unless the color itself is an append-only log (then nothing is lost, color grows) |
| (b) Dedicated context place + read/test arc | Double-headed arc: transition tests/inspects the context token without consuming it. Classic CPN has no pure read arc; simulate with consume+produce of the *same* token in one firing | Models "look but don't change" and shared read access; the simulation is atomic so no interleaving hazard in the projection, but purists note it is not a primitive |
| (c) Fusion places | One place shared across subnets/pages (hierarchical CPN) | Right model for context shared by subagents/sub-workflows; needs hierarchy support in the view |
| (d) Inhibitor arcs | Transition enabled only when a place is empty (extension beyond classic CPN; makes nets Turing-complete) | Models negative conditions ("no pending approval", "not cancelled"); beyond CPN, use sparingly and label as extension |
| (e) Hierarchical substitution transitions | A transition stands for a whole subnet, with port/socket place fusion | Right model for subagent runs and multi-step tools; detail on demand |

### Recommended RAXOR projection model (adopted)

Observability projection only — nothing evaluates guards or fires
transitions; the net is derived from persisted parts/approvals.

- **Conversation context = one colored token** in a `context` place,
  color set `context`, with an append-only provenance log.
  **Version definition (LI correction, 2026-12-24): version counts
  state-changing writes only.** The initial prompt initializes
  `context v0`; transform/side-effect writes bump v{n}→v{n+1}.
  Readonly incorporation, reasoning, intermediate response and the
  final response append provenance **without** bumping — a
  20-read investigation stays at `context v0` with 20 incorporated
  sources in provenance, it does not become v20.
- **Enriching tool call** (read/search/fetch) = readonly transition
  with a **test-arc pair** (option (b), simulated consume+produce of
  the *same* token) to/from the **same context place and version**;
  the incorporated source is appended to the token's provenance /
  incorporated-sources list. Arc label:
  `readonly · enrich · v{n} unchanged`, out arc
  `OUT context v{n} · provenance +source`.
- **Transforming tool call** (edit/generate/compute) = consume/produce
  write: new context place `context v{n+1}` (Detailed) / version
  range on the arc (Concise).
- **Side-effect tool call** (shell/write/network) = write transition
  with a **guard** (capability policy) and an **error arc** to
  `tool_failed`; bumps the version like transform.
- **Observing tool call** (status/list) = readonly test-arc pair,
  **no version bump, not incorporated**: context inspected only
  (`inspected:` provenance entry, arc bound `incorporated=no`).
- **HITL approval = guard predicate evaluated by a human.** The guard
  "script" is the annotation `capability + target + policy revision`;
  the transition is enabled only when a human makes the predicate true
  (Allow Once / Always Allow), and the decision (status, scope,
  decided_by, decided_at) is recorded in the token color / audit —
  formally the same slot a CPN guard expression occupies, with a human
  as the evaluator. Auto-granted approvals are guards already proven
  true by a prior binding (capability grant).
- **Elicitation = guard binding free variables**: the question flow
  binds the variables the guard/arc expressions need before the
  transition can fire.
- Subagents remain substitution transitions (e) with fusion-place
  context sharing (c) as the documented future refinement; inhibitor
  arcs (d) are reserved for "no pending gate" style conditions and
  would be labelled as an extension if projected.

### Tool-call classification taxonomy (shipped)

`classifyToolCall(kind, title)` in `apps/raxor-ui/src/workflow.tsx`:
ACP kind first, title heuristics as fallback (agents vary).

| Class | ACP kinds / titles | Arc semantics |
|---|---|---|
| enrich-context | read/search/fetch; read/find/grep/load/query… | readonly test-arc pair, same place/version; source incorporated into provenance |
| transform-token | edit; write/generate/refactor/compute… | consume/produce write, version +1 |
| side-effect | execute/delete/move; run/shell/install/send… | guard + error arc, version +1 |
| observe | status/list/show/check/inspect… | readonly test-arc pair, inspected only, no version bump |

### What shipped this refinement

- **Tool-level granularity toggle** (Run level / Tool level) in the
  Workflow panel. Tool level derives the net above from persisted
  `messages.parts_json` tool parts + approval rows (last 24 tool
  calls): `context v{n}` places only at write boundaries (readonly
  transitions loop back to the same place), one transition per tool
  call labelled with its class, read arcs (blue dotted), guard arcs
  (amber dashed), error arcs, final context token.
- **HITL-as-guard**: approvals render as guard transitions before the
  tool they gate; tooltip/detail shows `guard.predicate`,
  `guard.policy`, `guard.decision`, `guard.decided_by`,
  `guard.decided_at`.
- Unit tests for the taxonomy + projection builder
  (`apps/raxor-ui/src/workflow.test.ts`); Playwright covers the toggle,
  context places, class labels and guard tooltip.

## Duality: diagram = concise index, elements = detail (LI, 2026-12-24)

LI's understanding is correct and is now the design principle: **the
Petri diagram and the chat are two views of the same conversation
history items.** Every history item is mapped both to an assistant-ui
element in chat and to a net item in the diagram. Therefore the
diagram stays concise (an index) into the linear history.

**Refinement (LI, 2026-12-24, shipped): click navigates history,
no bottom detail panel.** Clicking a node/token/arc scrolls the chat
body to the mapped assistant-ui element(s) in linear history and
flash-highlights them (`scrollIntoView` + highlight ring), instead
of re-rendering copies in a detail pane below the diagram. History
elements carry stable anchors (`data-rx-anchor`:
`message:<id>`, `part:<messageId>:<type>:<index>`,
`tool:<messageId>:<toolCallId>` — qualified because tool ids repeat
across runs — `approval:<id>`, `elicitation:<id>`,
`artifact:<id>`); diagram items carry the source ids
(`NetDetail.anchors`, derived from parts/approvals/artifacts).
Aggregated concise nodes scroll to the first grouped item and
highlight all of them. Run-level places/transitions map to the
run's history slice (input→user message, approval→approval cards,
done→assistant message, prompt/complete→tool steps + message).
Hover keeps the compact formal card (guard predicate, token
payload/timestamps, arc inscription — annotations with no history
element of their own); a one-line status under the diagram reports
how many history items were highlighted (or that none match the
current thread). The dialog stays open and movable; clicks do
**not** auto-shrink it (the user is navigating *from* the diagram
and may click several nodes) — a minimise button in the title bar
collapses it to the title bar to reveal the highlighted element,
expand restores the prior geometry.

### 1:1 mapping: chat history item ↔ net item ↔ element

| Chat history item | Net item | Element (in chat; diagram click scrolls to it) |
|---|---|---|
| Initial prompt (user message) | `user input` source place → **Prompt transition** → `context v0` token (start) | User bubble |
| Reasoning chunk | **Reasoning transition** (test-arc pair, version unchanged, plan provenance) fanning out via **plan arcs** to the tool transitions it plans | Reasoning (collapsible) |
| Intermediate response | Response transition, provenance append, version unchanged | MarkdownText |
| Final response | **Final response (complete) transition** → `done · answer` place with answer token | Assistant message |
| Tool call | transition (class: enrich/transform/side-effect/observe) | Tool timeline step (19/21) with args/result, Terminal/Diff |
| Approval request/decision | HITL guard transition + guard arc | Approval card (61) receipt |
| Elicitation question/answer | HITL guard transition binding free variables | Option list (62) / Question flow (63) |
| Plan update | annotation on run token; enabled-step projection | Agent plan (57) |
| Subagent update / child message | substitution transition (future: fusion-place context) | Subagent list (58) / Task card (59) |
| Artifact produced | output token color / artifact place annotation | Artifact card (65) |
| Notice / compaction | session-activity entry; context version note | Toast/callout + Session activity |
| Usage update | context token color (used/size/cost) | ContextDisplay ring + breakdown |
| Session info / mode / config / commands | session state annotation on context token | ThreadList title, status strip, mode selects, slash palette |
| Run lifecycle | places input/running/waiting/done/failed/cancelled + run token | Agent status (60), Runs panel |
| Recommendation | enabled-transition suggestion annotation | Recommendation card (64) |

### Concise by default (shipped)

- **Concise** (default at Tool level): repeated tool transitions
  aggregated by source+class+kind+verb (`Viewing ×18 ENRICH-CONTEXT`),
  guard transitions grouped (`approve: shell.exec ×2`), context
  collapsed to one place — `context v0` when there are no writes
  (sublabel: incorporated count · 0 writes), else `context v0` / `context v0…v{n}` (writes)
  where n = writes. Prompt / aggregated Reasoning (plan fan-out to
  tool groups) / aggregated Response / Final response transitions
  complete the net. Node count bounded regardless of history length
  — unit-tested at 600 tool calls. Aggregation is global by key
  (first-seen order); interleaving order lives in chat history and
  Detailed mode.
- **Detailed** (toggle): one transition per tool call (last 24),
  reasoning segments chained in stream order each fanning plan arcs
  to its following tools, new context place only at write boundaries.
- Run level was already a fixed concise projection; its
  input/prompt/approval/complete/done items now carry the selected
  prompt unit's history anchors.

### Prompt filter + forest (LI, 2026-12-24)

Multi-prompt conversations: a **prompt filter dropdown** in the
Workflow dialog title bar — **Latest prompt** (default), **All
prompts (forest)**, or a specific prompt `#n <truncated label>`.
Selection persists per conversation (localStorage). History is
segmented into prompt units (user message + following assistant
parts; approvals allocated by run_id, then occurrence order).
Forest = one concise subnet per prompt (latest 6, bounded; older
prompts reachable via the dropdown), id-prefixed, laid out one row
per prompt, with **classified source places shared** across subnets
(fusion places — one worktree/lake/web/external/session/user place,
token never consumed by reads). Run level follows the same
selection (latest run / forest of run nets / the selected prompt's
run). Forest subnets are concise even in Detailed density; Detailed
applies to a single selected/latest prompt.

### Click = scroll-to-element (shipped; supersedes element detail pane)

The first duality pass rendered the shared element components again
in a detail pane under the diagram; LI's refinement replaces that
with navigation to the originals in linear history (above):

- tool transition → its tool timeline step(s) in chat
- guard transition / guard arc → the approval card/note in chat
- context/source place/token → the grouped tool steps from that
  context/source; arc → the tool/approval it carries
- run transitions/places → the run's message/tool/approval slice

Hover remains a compact formal summary card; click is navigation.

## Source places: readonly edges + worktree token (LI proposal, 2026-12-24)

LI: explore/grep/read and other non-side-effect tool calls modelled as
dashed readonly edges from classified context places (workspace
worktree, different data sources); maybe worktree version/commits as
different tokens. Suggestion adopted, with one refinement:

### Model

- **Classified source places** are fusion/read places: one shared place
  per source per conversation, dashed-border circle, token never
  consumed by a read. Sources: `worktree`, `lake` (artifact lake),
  `web`, `external` (filesystem outside the bound root — kept distinct
  from `web` so aggregation does not merge fetches with local reads),
  `session` (agent memory/session), `user` (user input/attachments).
- **Readonly arc** (teal dashed, `arc_kind=readonly`): source place →
  tool transition. The transition node is **kept**, not collapsed to a
  direct source→context edge: it carries identity, status, guard,
  aggregation (`Read ×12`) and element detail; the arc carries the
  readonly semantics. A direct edge would lose failure/guard state.
- **Observe vs enrich** is decided by incorporation, not by tool name
  alone: observe = result inspected, not incorporated into the context
  color (no version bump, arc bound `incorporated=no`); enrich =
  result incorporated into the context token's provenance list at
  the **same version** (LI correction: readonly out-arcs must not
  lead to a new context version)
  (`incorporated=yes`). Same source, same dashed arc, different
  context-token effect — formally a read/test arc in both cases, with
  the output arc expression differing.
- **Writes** (transform/side-effect targeting worktree/lake/external)
  get a solid produce arc transition → source place: the source token
  is the thing changed. Reads never change it; writes version it.
- **Aggregation** in concise mode is by source+class+kind+verb, so
  `Read ×12` from the worktree and `Fetch ×3` from web stay separate.
  Concise bound is now ≤8 places (context + ≤6 sources + failed) +
  2×8 transitions, independent of history length.

### Worktree token (commits are versions, not places)

The worktree is **one colored token** in the `worktree` source place:
`{root, name, branch, head, version, dirtyWrites, writes[], commits[]}`.
`version` increments per transform/side-effect write to the worktree —
a projection version, not a git object. Commits are **token versions
in provenance** (detail lists `commit <hash> on <branch>`), not
separate places: a place per commit would explode the concise index
and commits are states of the same token, exactly like context
versions. Branch/HEAD are parsed from tool titles/results when present
(e.g. `[main abc1234]`); the bound root/branch come from the
conversation's workspace/worktree rows. `dirtyWrites` counts writes
since the last observed commit — derived, **not** `git status`.
Clicking a source place scrolls to its tool steps in history.

Other source tokens: lake = artifact ids/versions, web = URLs fetched,
external/session/user = targets. Detail for a source place renders the
same elements as chat: tool timeline steps from that source, artifact
cards, provenance activity, workspace root/branch.

### Classification + limits

`classifyToolSource` (workflow.tsx): URL/fetch → web; artifact/lake →
lake; memory/recall → session; attachment/upload → user; absolute path
inside bound root → worktree, outside → external; relative path →
worktree (agent cwd is the bound root); file/git/build titles →
worktree; otherwise session. Limits, honestly: no git API in the
projection (branch/HEAD/dirty are derived from history, may be absent
or stale); classification is heuristic over ACP kind/title/targets and
can mislabel (hover card shows the target so it is checkable); a tool
reading several sources is attributed to its first target only.

## Causal order, concurrency, human thinking (LI, 2026-12-24)

LI asked three modelling questions. Short answer: **yes, all three
model reliably as an observability projection** — with one honesty
boundary: *observed order* is exact, *causality and parallelism are
inferred*. ACP persisted parts carry stream order but no per-tool
timestamps or dependency ids, so nothing in the data proves a given
reasoning segment actually used a given tool result, or that two
adjacent tool calls truly overlapped in execution. The diagram
therefore labels these arcs "observed order" / "∥ concurrent
(inferred)" rather than claiming proof. If a future ACP revision
exposes tool start/end times or explicit dependencies, the same
arcs upgrade from inferred to proven with no model change.

### 1. Reasoning based on a tool response: result → reasoning chain

Formally a Petri net is bipartite (places ↔ transitions), so a tool
transition cannot arc directly into a reasoning transition. The
result flows through a place, which is also the honest model: the
tool produces a **result token**, the next reasoning consumes it.

- Detailed net: history segments render in true stream order
  (reasoning segments interleaved with tool batches as they
  occurred, never one aggregated fan-out). Each tool batch joins
  into a `result` place; a **causal arc** `result → next` feeds the
  following reasoning / response / final transition, labelled
  "result → next (observed order)" with bound values recording the
  inference. Reasoning then fans **plan arcs** to the next batch.
  So the chain reads: Reasoning #2 —plan→ tools #3–#5 —result→
  Reasoning #6 —plan→ tool #7 —result→ Final #8.
- **Order badges**: every transition carries `#n`, its 1-based
  observed stream position (prompt = #1). Arc labels and tooltips
  repeat batch/order so order survives aggregation and dragging.
- Concise net: aggregation merges tool groups across batches, so
  exact interleaving lives in Detailed mode / chat history; concise
  groups carry `order #a,#b` + batch list in their description, the
  context→reasoning arc is labelled "results inform reasoning
  (observed order)", and tool out-arcs are "result → context".

### 2. Concurrent fan-out: AND-split fork / AND-join

A **batch** is a maximal run of consecutive tool segments between
reasoning/text segments (`deriveCausalBatches`). Batch size > 1 is
annotated **concurrent**: reasoning emits **fork arcs**
(`plan ∥ fork`, AND-split), each tool transition carries a `∥`
badge + lane `k/n`, and all batch tools arc into one
`result ∥×n` place (**join arcs**, AND-join) before the next
reasoning — i.e. the next reasoning is enabled only after the whole
batch's results are in, which is exactly the observed stream shape.
Batch size 1 is sequential (plain plan/result arcs, no ∥). Tools
separated by a reasoning segment are never concurrent with each
other: the reasoning transition is the synchronization point.
Layout puts batch members in parallel lanes (same layer, stacked
slots) in Detailed mode. Inference limit, stated on the arcs:
adjacency between reasoning segments proves the agent *issued* them
as one fan-out; without timestamps it does not prove overlapping
execution — a serializing agent would look identical.

### 3. Between prompts: Human-thinking transition

Yes: `done · answer` place → **Human thinking** transition
(action `human`, assignee human) → `prompt ready` place → next
Prompt transition, with the shared `user input` source place also
arcing into the human transition (answer read + intent in, next
prompt out). Duration is the observed wall-clock gap (previous
assistant message `created_at` → next user message `created_at`)
when timestamps exist, labelled on the transition (`Human
thinking · 3m`); it is not proof the human spent the gap thinking.
Forest view links consecutive prompt subnets this way (shared
source places stay fusion places); single-prompt view shows
start/end stubs (`prev answer → Human thinking → Prompt`, and
`Final → Human thinking → next prompt …`) so the chain is visible
without the neighbouring subnet. Approval/elicitation waits inside
a prompt are already human transitions (guard predicates); this
completes the picture: every human wait in the conversation is a
transition, every agent step is a transition, tokens carry state
between them.

Reliability summary: sequence numbers, batch grouping, fork/join
shape, and human-gap duration are derived deterministically from
persisted history (unit-tested); causal dependence and true
parallel overlap are inferred from adjacency and labelled as such
on the arcs themselves.

## Export / import (self-contained JSON)

The diagram toolbar exports `raxor.petri-export/v1` JSON and imports
it back (file picker or drag-drop onto the diagram). The file is
self-contained: net graph (places/transitions/arcs with detail
annotations), token marking + enabled transitions, view state
(Petri/DAG, run/tool, concise/detailed, prompt selection), effective
node positions, and the embedded linear history (messages, parts,
approvals) that click-detail resolves against — so it renders the
same visuals after the original conversation is deleted, with no
server attached. Credential-shaped fields are stripped on export.
Import validates schema/version, net ids, arc references and finite
positions with human-readable errors; the imported snapshot is
read-only (banner + Exit import returns to the live net) and node
clicks list the embedded history items instead of scrolling chat.

This projection export is distinct from the executable-workflow
export (`raxor.workflow-run-export/v1` /
`raxor.workflow-template-export/v1`, Wave R6): that one carries the
pinned template definition and the run's tokens/executions/tasks/
events/usage/timing/resources/admission records, imports as a
read-only historical run (no effect replayed), and is documented
in `docs/MIGRATION.md`. The projection remains observability-only;
the executable viewer is the launch panel's readonly xyflow net.

## Discussion items for LI

1. Projection granularity: run-level + tool-level both shipped; project
   subagents as substitution transitions with fusion-place context next?
2. Which observed attributes matter most in tooltip/detail (guard, retry,
   timeout, cost, model)?
3. Color sets beyond `run`/`context`/sources (tool, approval tokens)?
4. Ever need authored nets / engine, or projection-only permanently?
5. Source places: keep `web` and `external` distinct (adopted), or merge
   as one web/external place? Show source places in run-level net too,
   or tool-level only (current)?
6. Worktree token: worth a real server git-status endpoint (branch/HEAD/
   dirty from the host) to replace derived values, or is projection
   derivation enough for observability?
