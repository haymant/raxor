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
   guard/action/retry/timeout/HITL/agent/IO), click detail panel;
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

## Discussion items for LI

1. Projection granularity: one token per run today — project tool calls /
   subagents as transitions+tokens too, or keep run-level?
2. Which observed attributes matter most in tooltip/detail (guard, retry,
   timeout, cost, model)?
3. Color sets beyond `run` (tool, approval, artifact tokens)?
4. Ever need authored nets / engine, or projection-only permanently?
