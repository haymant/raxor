# RAXOR Deterministic Workflow Architecture Decision Record

**Status:** Accepted (LI, 2026-12-25) — explicit reversal of the
projection-only decision in `docs/ADR.md` §10 and `docs/WAVES.md` E7.
Slice 1 (deterministic-only workflow launch, §15.1–7) and the Pilot
agent-task wave (§15.8–12: `raxor.agent_task` ACP execution, gates,
retry/unknown-effect reconciliation, cancellation, restart recovery,
dynamic expansion overlays) and conversation conversion (§15.13:
explicit source scope + hash, deterministic compiler and untrusted
LLM-draft validation, per-transition side-effect classification,
review UI, explicit publish to an immutable revision, proposal
never executable) are implemented. Waves R0–R6 are done: R0 RIGA
inventory + execution contracts; R1 deterministic parity; R2
tool/subagent parity; R3 usage accounting; R4 monotonic timing,
resource telemetry and local-model preflight; R5 resource-aware
admission; R6 migration guidance (`docs/MIGRATION.md`), parity,
export/import for executable runs, and the flag default decision
below. Criteria §15.14–20 are covered by the R2/R4/R5/R6 tests
named in each wave status.

**LI decisions recorded at acceptance (2026-12-25):**

- Authoring v1 is JSON import + form publish; no graph editor.
- The readonly executable viewer renders in the existing xyflow
  panel family, distinctly labelled from the history projection.
- Templates/runs are per-owner, no sharing.
- Secrets are references only (`{"secret_ref": ...}`), never
  plaintext in templates, runs, or events.
- Launch stays a separate palette action (`Run workflow…` /
  `Create workflow…`); profiles do not dispatch workflows.
- `RAXOR_WORKFLOWS` opt-in at acceptance; **Wave R6 decision:
  workflows on by default** (Pilot passed), flag kept as kill
  switch — explicit `0/false/no/off` makes template/run endpoints
  return 404 and hides Run/Create workflow; the projection
  remains available either way.
- Registered handlers: `builtin.validate`, `builtin.map`,
  `builtin.join`, `builtin.copy_artifact`, and `raxor.agent_task`
  (Pilot execution implemented; see status above).
**Repository:** `https://github.com/haymant/raxor`
**Audience:** Raxor maintainers and implementation agents
**Date:** 2026-12-25
**Reviewed baseline:** Raxor `41e3611`; RIGA `7f0bc6e`
**Scope:** Formal conversion from conversation history to executable workflow templates; deterministic workflow execution inside the Raxor product; selective reuse and migration of RIGA execution capabilities; measurement and resource-aware planning.

## 1. Decision

Raxor will grow from an ACP coding-agent workspace with a Petri-net observability projection into a **conversation-native deterministic workflow harness**. The product remains Raxor. There will be no separate Raxor Harness brand or second user-facing application.

A conversation may contain ordinary coding-agent runs, workflow-definition discussions, and workflow runs. A workflow run is a distinct durable execution object linked to its conversation. It is not an ACP session. The workflow engine owns deterministic control flow and invokes ACP agents only for transitions that require agent reasoning or coding.

Raxor will treat workflow conversion as a formal compilation boundary. Conversation content can produce a proposed workflow draft, but only a validated, reviewed, immutable template revision can be instantiated. Published workflows execute from their structured definition and parameters, not by asking an LLM to reinterpret the original conversation each time.

Raxor will selectively carry RIGA capabilities across behind Raxor-owned interfaces. It will not wholesale embed RIGA's application, local persistence model, provider catalog, or UI. RIGA is a source of tested agent/tool/subagent behavior and local-model resource-fitting ideas. Raxor remains authoritative for conversations, workflow definitions and runs, permissions, artifacts, effects, events, and run-level measurement.

This decision explicitly reopens E7 in `docs/WAVES.md`. E7's projection-only implementation remains the current behavior until the staged work below is completed. `docs/ADR.md` and `docs/DECISIONS.md` must be revised when this ADR is accepted; implementation must not claim deterministic execution before the corresponding waves pass their acceptance tests.

## 2. Context and current state

Raxor already has useful foundations: versioned profiles, conversations and messages, ACP sessions, run records, persisted message parts, durable approvals and elicitations, event replay, artifacts, a Petri projection, and the `raxor-workflow` crate. The crate has graph, token, join, retry, cancellation, effect-ledger, and lease/fencing concepts. The server currently creates a workflow projection for an ACP run. It does not execute a user-authored workflow graph as the run's control plane.

The workflow panel already presents the Petri graph and conversation history as linked views. Stable history anchors connect messages, message parts, tool calls, approvals, elicitations, and artifacts to projected graph items. Keep that useful duality. Extend it so executable workflow events and transition/task records have the same durable anchors, rather than replacing the chat UI or duplicating content in a separate workflow transcript.

The current profile path is ACP-oriented. A run resolves `profile_id` to a profile's `agent_id`, selects an ACP session, and invokes the agent. The `profiles.workflow_template_id` column exists, but the runtime does not use it to dispatch a workflow. A workflow template must not be made executable merely by filling that field. Workflow execution requires explicit routing, a start contract, parameter validation, a workflow-run identity, and server-side lifecycle handling.

Raxor's current workflow documentation says the Petri layer is an observability projection and that authored-net execution is out. This ADR proposes an intentional scope change. Keep existing projection-only behavior working during migration. Add deterministic execution as a separate, tested path before routing normal ACP runs through any new abstraction.

RIGA `7f0bc6e` contains a substantial agent harness: provider request and tool-call loops, profile-limited tool sets, concurrent subagent dispatch, cancellation propagation, local and remote model paths, session/history persistence, token-usage accounting, and local GGUF GPU-layer fitting against available device memory. It does not provide Raxor's server-authoritative workflow/event/effect model. Its subagent task elapsed events report `elapsed_ms: 0`, and its resource fitting is a local-model load-time decision, not general per-task CPU/RAM/GPU telemetry or a workflow scheduler. Raxor must not claim those missing measurements as an existing RIGA feature.

## 3. Goals

1. Start a published workflow without an LLM call. The server must be able to validate, create, resume, and advance a workflow from typed data and registered handlers alone.
2. Convert selected conversation history into a structured, reviewable workflow proposal with explicit source provenance and validation errors.
3. Represent linear conversation history, graph-shaped workflow definitions, and workflow execution as related but distinct views and aggregates.
4. Reuse Raxor's existing durable approval, elicitation, workspace, artifact, event replay, and authorization behavior.
5. Reuse proven RIGA agent/tool/subagent behavior where it fits a stable Raxor executor contract, while avoiding a wholesale fork or dependency on RIGA's internal persistence model.
6. Measure each workflow transition and nested task, including wall time, token usage where reported, and resource use where available. Preserve unknown or unavailable measurements as unknown; never fabricate zero values.
7. Use accumulated measurements for safe resource admission and planning. A plan may decline, queue, or choose a different executor when declared resource requirements exceed policy or observed capacity.
8. Keep the executor boundary portable. ACP providers such as Copilot and OpenCode can be used by workflow agent tasks, and another executor can be added without changing the workflow schema.

## 4. Non-goals

- Replacing the Raxor product name or maintaining a separate workflow-branded application.
- Replacing ACP sessions with workflow sessions, or pretending a Petri-net execution is an ACP session.
- Executing arbitrary user-supplied Rust, shell, JavaScript, Python, or expression strings as workflow handlers.
- Replaying external side effects as if they were pure deterministic functions.
- Claiming exactly-once execution for external APIs that do not support idempotency or status lookup.
- Requiring every existing conversation to become a workflow or converting all chat history automatically.
- Requiring an external hosted queue or stateless deployment in the first execution slice. The local in-process worker remains the first target; the hosted-world deferral E6 remains in force.
- Reimplementing RIGA wholesale, including its UI or local session store.
- Building an opaque general-purpose scheduler before Raxor can record reliable task identity, status, duration, and resource samples.

## 5. Core concepts and identity boundaries

The following objects have separate identities and lifecycles. Shared IDs and foreign-key references connect them; they are not collapsed into one large schema or one universal JSON payload.

| Object | Meaning | Owns |
|---|---|---|
| Conversation | Human-visible thread and ordered message history | Conversation identity, branches, user and assistant messages, selected context |
| Message / message part | Durable conversation content and rendered agent/tool activity | Ordered text, reasoning, tool-call display, approvals, artifacts, and stable UI anchors |
| Profile revision | Versioned execution configuration | ACP agent or workflow-template defaults, policies, model and tool settings |
| Workflow template | Immutable, parameterized graph definition | Petri places, transitions, arcs, typed parameter schema, executor references, policies |
| Workflow run | One instantiation of one exact template revision | Captured parameter values, initial marking, current state, cancellation and terminal status |
| Transition execution | One attempt to fire a transition for a token binding | Start/end timestamps, attempt, lease, status, failure, measurements, effect references |
| Task | One unit of work, such as an ACP agent task, deterministic handler, or subagent | Parent/child relation, executor identity, lifecycle, inputs/outputs, timing and measurement links |
| Tool call | One invocation of a named tool | Validated arguments, call identity, approval, result/error, external correlation, associated task |
| ACP session | Provider-owned coding-agent conversation context | ACP provider session ID, agent identity, branch, workspace, negotiated capabilities |
| Event | Immutable, ordered statement of a state change or observation | Causal identifiers, schema version, recorded time, actor/source and payload |
| Effect | One externally visible side effect or semantic request | Intent, idempotency key, outcome, uncertainty and reconciliation state |
| Artifact | Durable file or content object | Content hash, storage key, MIME type, size, provenance and lifecycle |

Use `conversation_id`, `workflow_template_id`, `workflow_revision_id`, `workflow_run_id`, `run_id`, `transition_execution_id`, `task_id`, `tool_call_id`, `acp_session_record_id`, and `artifact_id` where applicable. A child agent task or subagent run records its parent. Events include `correlation_id` and `causation_id` so a UI can navigate from a graph step to the source message or tool element and back.

Do not assign the same ID to an assistant-ui message part and its execution record. A part is the renderable projection. The execution record is the typed, durable operation. Store a reference from the part to the tool-call/task/event identity where appropriate. Preserve provider-specific IDs in separate fields.

### 5.1 Relational ownership and `run_id`

Use separate `workflow_templates`, `workflow_template_revisions`, `workflow_runs`, `workflow_tokens`, `transition_executions`, `tasks`, `tool_calls`, and `workflow_events` records. `workflow_template_revisions` are immutable definitions; enforce `UNIQUE(workflow_template_id, revision)`. Existing `workflow_revisions` remain the revision records for the current per-run workflow/projection model until a separate migration explicitly consolidates or renames them; do not silently reuse that name for template revisions.

`workflow_runs` is the authoritative parent execution aggregate for an executable graph. A deterministic-only workflow creates a `workflow_runs` row and **does not** create a `runs` row or an ACP session. `runs` remains the record for an agent/provider run. An ACP task launched by a workflow creates a child `tasks` row and a `runs` row linked to its `task_id` and `workflow_run_id`; add a nullable `parent_task_id` or equivalent relationship through a migration rather than overloading `parent_run_id` to point at a task. The workflow run links to the conversation and immutable template revision. The current `workflows` row may remain a per-run graph projection and may link to `workflow_run_id`; it is not the workflow template.

Minimum ownership fields: `workflow_runs` has `workflow_run_id`, conversation/template/revision foreign keys, status, `event_sequence`, and pinned parameter snapshot; `workflow_tokens` has its owning `workflow_run_id`, stable token key, place key, payload reference, and provenance; `transition_executions` has its owning workflow run, transition key, token-binding key, and attempt number; `tasks` has workflow/parent-task references where applicable; `tool_calls` has task and external-call references; `workflow_events` has workflow-run ID, sequence, kind, schema version, and payload. Enforce unique `(workflow_run_id, token_key)`, `(workflow_run_id, transition_key, token_binding_key, attempt)`, and `(workflow_run_id, sequence)` keys. Persist command idempotency in a unique table keyed by `(actor_id, command_kind, idempotency_key)` with canonical request hash and resulting workflow-run ID. These are minimum logical contracts; migrations may add columns without changing ownership.

`workflow_tokens` and `transition_executions` are materialized execution state. `workflow_events` is the append-only audit/replay stream. The materialized marking is authoritative for current-state queries and must be transactionally consistent with the event that records each accepted state change. Events are not the only source from which every request must replay the complete graph. Rebuilds and integrity checks must be able to reconstruct and verify materialized state from the event stream and pinned template plus accepted expansion overlays.

## 6. Conversation storage and formal workflow conversion

### 6.1 Conversation is canonical history, not a Petri graph

The conversation is an ordered history stream, currently represented by Raxor's persisted `messages` rows and `parts_json`, with run and branch references. This representation remains the canonical content record during the first implementation waves. It is not itself an executable workflow definition.

For future event-log evolution, append typed conversation and execution events using the shared envelope below, then build message, workflow, and UI state as projections. Do not force a full event-sourced rewrite of conversations as a prerequisite for the first deterministic workflow. Provide an adapter from current persisted messages and parts into the conversion input. The server remains authoritative; the UI must not be the only copy of accepted content or execution state.

A conversation can contain multiple runs using different ACP profiles. The human-visible timeline is shared. ACP session context remains provider/agent/branch/workspace-specific and is not automatically copied from another provider merely because its messages are visible. Any workflow agent transition that needs prior conversation context must specify a context policy and provide an explicit bounded context package or a deliberately selected ACP session. Never imply that the provider has seen transcript messages it did not receive.

### 6.2 Conversion is compile, validate, review, publish

The conversion operation consumes an explicitly selected source scope, such as one prompt unit, a selected branch, or a set of user-selected messages and tool/approval parts. The source scope is persisted in the proposal with source conversation ID, branch ID, ordered message/part IDs, and a content hash. Excluded branches or messages are not silently included.

An LLM may propose a draft from that scope. It is an untrusted authoring assistant, not the compiler, policy engine, or executor. The server parses the draft into versioned structured data and validates it deterministically. Validation includes:

- schema version and allowed field/type checks;
- unique stable node, place, transition, and arc keys;
- valid place/transition bipartite arcs and references;
- valid start and terminal conditions, reachable nodes, and no accidental dead ends;
- bounded fan-out and declared join behavior;
- parameter names, types, defaults, required values, and secret/reference handling;
- registered executor IDs and compatibility with required capabilities;
- approval, workspace, tool, network, and resource policies;
- retry and timeout bounds, cancellation path, and failure behavior;
- bounded graph size, nesting depth, and payload size;
- template hash and provenance to the source conversation snapshot.

The UI shows the proposed graph, parameters, executor and permission requirements, and validation failures. The user reviews and explicitly publishes the draft. Publication creates an immutable template revision with a content hash. Editing a published template creates a new revision. A workflow run pins the exact revision and parameters; subsequent edits do not alter that run.

Conversation-to-workflow conversion must preserve provenance for each proposed transition. For example, a transition can reference the source tool-call/message parts that motivated it. The compiler may identify reusable deterministic actions, but it must not infer that a displayed tool call is safe to repeat. It must classify known side effects and require a retry/idempotency policy or explicit user review.

### 6.3 Safe template representation

Templates use a versioned JSON schema, with a typed Rust representation in `raxor-workflow` and generated/validated TypeScript types for the UI. JSON is an interchange and snapshot format, not an excuse to execute arbitrary code in fields.

A transition declares an action class and a registered handler key. Examples include `builtin.validate`, `builtin.map`, `builtin.join`, `builtin.copy_artifact`, `raxor.agent_task`, and a registered tool adapter. Handler names are resolved from a server-owned registry. Templates may provide schema-validated arguments, not executable source code.

Guard v1 is a typed JSON AST evaluated by Raxor, never a source string or `eval`. Its discriminated forms are `{op:"always"}`, `{op:"exists",path:JsonPointer}`, `{op:"eq"|"neq",path:JsonPointer,value:JsonScalar}`, `{op:"in",path:JsonPointer,values:JsonScalar[]}`, `{op:"gt"|"lt",path:JsonPointer,value:number}`, `{op:"all_of"|"any_of",args:Guard[]}`, and `{op:"not",arg:Guard}`. A `JsonPointer` is an RFC 6901 pointer rooted only at `/params/...` or `/tokens/<input-place-key>/...`; `JsonScalar` is null, boolean, number, or string. Equality requires matching JSON types; `gt`/`lt` require finite numbers. `exists` on a missing path is false; other missing paths are false. Type mismatches are template-validation errors where statically knowable, otherwise false at evaluation. Bound AST depth, node count, string length, array length, and evaluation steps. The v1 mapping language supports typed field copy from an input token/parameter JSON Pointer to an output pointer and literal constants; transformations beyond those operations use a registered handler. A richer expression language is post-v1.

Each registered handler exposes a `HandlerSpec` containing `handler_key`, `schema_version`, `input_schema`, `output_schema`, `effect_class` (`pure`, `local_idempotent`, or `external_non_idempotent`), `supports_cancel`, and `retryable_error_classes`. The registry is server-owned and versioned. A published template pins the handler key and schema version. Runtime startup fails visibly if that exact handler contract is unavailable; it must not silently substitute a handler version. `builtin.*` deterministic handlers and `raxor.agent_task` async semantic executors are separate interfaces. Deterministic handlers may be bounded async for local I/O, but they do not own worker scheduling, persistence, or retries.

## 7. Petri workflow execution model

### 7.1 The server fires transitions

The UI may display enabled transitions and lifecycle status, but it cannot directly mutate markings or fire transitions. A user action such as approve, cancel, retry, or resolve-unknown-effect is an authenticated command handled by the server. The server validates it against the active workflow revision, current marking, permissions, and idempotency state.

The workflow engine begins deterministically. Creating a workflow run requires no LLM. A worker evaluates the validated net, applies typed guards and policy, claims an eligible transition, and invokes either a deterministic handler or a semantic executor. The event/effect record is written before an external action. Completion is validated and committed before tokens move to output places.

### 7.2 Petri semantics

The workflow definition supports places, transitions, arcs, color-set/type declarations, input/output mappings, guards, and explicit start/end definitions. A run has a marking containing typed tokens with stable IDs, payload references, and provenance.

- A transition fires only when its required input tokens are present and its guard/policy passes.
- Fan-out creates child tokens with deterministic child keys and parent-token provenance.
- Join policy is a typed object stored in the pinned template revision. V1 accepts `{ "kind": "all", "on_failure": "fail" | "emit_partial" }`, `{ "kind": "any", "cancel_remaining": bool, "on_all_failed": "fail" | "emit_empty" }`, `{ "kind": "quorum", "min_count": u32, "cancel_remaining": bool, "on_quorum_unreachable": "fail" | "emit_partial" }`, and `{ "kind": "best_effort", "deadline_ms": optional u64, "cancel_remaining": bool, "on_all_failed": "fail" | "emit_empty", "on_deadline_no_success": "fail" | "emit_empty" }`. `min_count` must be at least one and no greater than the declared child count. `all` completes after every child is terminal; `emit_partial` produces an output containing only successful child results, including an empty list if none succeeded. `any` completes on the first successful child; if all children fail it follows `on_all_failed`. `quorum` completes on the first `min_count` successes; when the remaining live children cannot reach quorum it follows `on_quorum_unreachable`, with `emit_partial` containing all successful results. `best_effort` collects all successes after every child is terminal, or at `deadline_ms` if set; at the deadline it requests cancellation of remaining children when configured and emits the successes already completed. If none have succeeded at deadline it follows `on_deadline_no_success`; if all children terminate with no success before deadline it follows `on_all_failed`. `emit_empty` is a successful join with an empty result list; `fail` is a failed join. Success ordering is the accepted event sequence, with task ID as a deterministic tie-break. A late result remains recorded on its child task and emits `LateJoinInputObserved`; it cannot mutate a join result already committed. No branch result is silently deleted.
- Current marking and transition-attempt rows are materialized in the database. Commit each accepted token move, transition status change, and corresponding `workflow_events` row in one database transaction. Allocate sequence by atomically incrementing the owning `workflow_runs.event_sequence` in that transaction and enforce `UNIQUE(workflow_run_id, sequence)`. SQLite must acquire a write-serializing transaction before reading/updating the counter (for example `BEGIN IMMEDIATE` or an equivalent supported path); Postgres locks the `workflow_runs` row (`SELECT … FOR UPDATE`) before incrementing. Do not allocate with an unprotected `MAX(sequence)+1` query. Commit the transition claim and effect intent before invoking an external effect. A conflict before invocation may retry that transaction; after invocation, retry only the database commit using the already captured result, or reconcile the effect by idempotency key—never invoke it again just because persistence conflicted.
- Failures route according to a declared policy. Unhandled failures stop the run in a visible failed state; they do not disappear into chat prose.
- Retry creates a new attempt record. It does not erase a prior attempt or blindly repeat an ambiguous side effect.
- Cancellation blocks new transitions, requests supported cancellation from running executors, and records remaining in-flight work until resolved or marked unknown.
- A dynamic subgraph never mutates the pinned template revision. The server appends a `GraphExpanded` event and a durable expansion overlay containing `expansion_id`, `parent_transition_execution_id`, added place/transition/arc specs, schema version, and provenance. Validate the overlay against the template's `max_dynamic_nodes`, `max_depth`, handler registry, join policies, and capability/resource bounds before accepting it. Runtime lookup is the union of the immutable pinned template revision and accepted expansion overlays in event order. Store the overlay and event atomically; replay reconstructs the same graph without consulting the agent again.
- A read-only operation may inspect a context/source token without consuming it, represented using the existing documented read/test-arc convention. A mutating operation consumes and produces the changed token/version with provenance.

The current projection's inferred concurrency or causal edges remain labelled as inferred. Executed workflow transitions have authoritative scheduler events and explicit dependencies, so the UI can distinguish planned/observed projection edges from proven execution order.

### 7.3 Workflow types and Raxor runs

A workflow run gets its own `workflow_run_id` and links to `conversation_id`, `workflow_template_id`, and `workflow_template_revision_id`. It does not require a generic `runs` row. ACP-only columns remain on provider-backed `runs` and ACP session rows; deterministic-only workflows never receive fake ACP IDs. A workflow agent transition creates a child task and a provider-backed `runs` row linked to the task and workflow run. This keeps `run_id` unambiguous: it identifies a Raxor provider/agent run, while `workflow_run_id` identifies an executable graph instance.

The child ACP `runs` row is linked to its `tasks` row and `workflow_runs` row through explicit foreign keys; do not overload `parent_run_id` with a task ID. It records the selected profile ID and revision, agent ID, provider session record, workspace/worktree, and policy snapshot. Ordinary top-level ACP conversations retain their existing path until the executor abstraction has parity and migration tests.

### 7.4 Dynamic agent work within a deterministic graph

A workflow may contain an agent/planning transition that returns proposed child work. The result is data, not an instruction to bypass the scheduler. Raxor validates each child against declared limits for count, depth, tools, provider/profile, workspace, timeout, and resource budget. Accepted child work is stored only as a validated expansion overlay plus `GraphExpanded`; it never edits `workflow_template_revisions`. The overlay is replayed with the pinned revision after restart. A fixed macro graph can therefore contain a dynamic, bounded fan-out while the choice to expand and its outcome remain auditable rather than silently changing the template.

Use ACP for agent-task execution where possible. An agent transition records the selected ACP profile revision and task prompt/input package. Tool calls emitted by ACP are observed and linked to the agent task; server-side policy and approvals remain authoritative. Raxor must not treat an ACP agent as the workflow scheduler or infer successful completion from a natural-language claim when the protocol/run state says otherwise.

## 8. Events, commands, and UI projection

### 8.1 Commands are requests; events are accepted facts

The UI sends commands. The server validates them and appends events only when the corresponding state change has been accepted. The command palette is a UI affordance; it is not the workflow registry, engine, or event bus.

For launching a published template, use authenticated `POST /api/v1/workflow-runs` with `conversation_id`, `template_id`, optional `template_revision_id`, typed parameter values, workspace/worktree, and an `Idempotency-Key`. The idempotency scope is `(actor_id, command_kind, idempotency_key)`. Hash the canonical validated client request, preserving whether `template_revision_id` was omitted; do not include a subsequently resolved “latest” revision in that request hash. After authenticating the actor and validating/canonicalizing request shape, check the idempotency record before resolving the latest revision: the same key and hash returns the existing workflow run (200) with its original pinned revision, while the same key with a different hash returns 409. On a new key, resolve an omitted revision to the latest published revision inside the creation transaction and persist that exact revision ID and hash. An unknown template/revision returns 404; an existing but unpublished revision returns 409. Do not create a run until authorization, parameters, workspace, revision, and idempotency checks pass. The transaction creates the workflow-run row, initializes `event_sequence`, and appends `WorkflowRunCreated` with initial `queued` status. A worker appends `WorkflowRunStarted` only when it actually claims and begins execution. Selecting a template from the palette does not emit `WorkflowDefinitionProposed`.

Commands use authenticated HTTP POST endpoints. The UI follows run state through the authenticated event endpoint `GET /api/v1/workflow-runs/{workflow_run_id}/events?after=<sequence>` using SSE and a stable sequence cursor; reconnect returns events after that cursor and a snapshot when the cursor is invalid or outside retention. The command response returns the workflow-run ID, resolved template revision/hash, current status, and event cursor. Cancel, retry, gate decision, and effect resolution use separate idempotent command endpoints scoped to their target record.

For conversion, use a distinct authenticated command such as `ProposeWorkflowFromConversation`. This may produce `WorkflowDefinitionProposed`, followed by `WorkflowDefinitionValidated` or validation-failure details, and then an explicit `WorkflowDefinitionPublished` after user approval. A proposal is never executable by virtue of being displayed in chat.

### 8.2 Event envelope

Every durable workflow event has a stable ID, run-local monotonic sequence, schema version, event kind, UTC recorded timestamp, source, actor, correlation ID, causation ID, and typed payload. Include process-local monotonic timing values for duration calculations where available; do not use wall-clock subtraction alone for intervals measured within one process.

```ts
interface RaxorEvent<T> {
  eventId: string;
  schemaVersion: "raxor.event.v1";
  conversationId: string;
  workflowRunId?: string;
  runId?: string;
  transitionExecutionId?: string;
  taskId?: string;
  sequence: number;
  kind: string;
  source: "conversation" | "workflow" | "acp" | "tool" | "approval" | "resource" | "server";
  actorId?: string;
  correlationId: string;
  causationId?: string;
  processEpoch?: string; // worker-boot UUID; required when monotonicNanos is present
  recordedAt: string;
  monotonicNanos?: string; // decimal nanoseconds; avoid JS number precision loss
  payload: T;
}
```

`sequence` is monotonic within the workflow-run event stream, not a global clock. Concurrent writers allocate it while holding the workflow-run row lock/write transaction described in §7.2. The database enforces uniqueness on `(workflow_run_id, sequence)`; legacy ACP-run events retain their existing run-scoped sequence and are not silently merged into this counter. Generate a new `processEpoch` UUID on each worker boot. Serialize `monotonicNanos` as a decimal string to avoid JavaScript integer precision loss. Duration code may subtract monotonic values only when both samples have the same non-null `processEpoch`; otherwise it closes the prior segment using its persisted elapsed total and starts a new segment. Use wall-clock timestamps for audit and downtime, not to replace same-process monotonic timing.

Event kinds include, at minimum:

- Definition lifecycle: `WorkflowDefinitionProposed`, `WorkflowDefinitionValidated`, `WorkflowDefinitionRejected`, `WorkflowDefinitionPublished`, `WorkflowDefinitionRevised`.
- Run lifecycle: `WorkflowRunCreated`, `WorkflowRunStarted`, `WorkflowRunWaiting`, `WorkflowRunResumed`, `WorkflowRunCancelRequested`, `WorkflowRunCompleted`, `WorkflowRunFailed`, `WorkflowRunCancelled`.
- Transition lifecycle: `TransitionEnabled`, `TransitionClaimed`, `TransitionStarted`, `TransitionCompleted`, `TransitionFailed`, `TransitionRetryScheduled`, `TransitionSkipped`.
- Task lifecycle: `TaskCreated`, `TaskStarted`, `TaskProgressed`, `TaskWaitingApproval`, `TaskCompleted`, `TaskFailed`, `TaskCancelled`, `TaskTimedOut`.
- Effects and gates: `EffectIntentRecorded`, `EffectOutcomeRecorded`, `EffectMarkedUnknown`, `EffectResolved`, `ApprovalRequested`, `ApprovalDecided`, `ElicitationRequested`, `ElicitationAnswered`.
- Measurement: `UsageRecorded`, `ResourceSampleRecorded`, `TaskMeasurementFinalized`, `CapacityPreflightCompleted`.

Events are append-only. Corrections are new events with causation references. Event payloads are schema-versioned and contain references to large artifacts rather than embedding arbitrary file contents. Do not store secrets or unrestricted prompt/file content in operational event payloads.

### 8.3 Conversation and workflow views

The conversation timeline remains ordered by its message/part sequence. Workflow events project as typed activity rows/cards in the same assistant-ui thread, grouped under the workflow run. Agent output, deterministic step results, approval cards, and artifacts use the existing Raxor elements where possible. A graph item links to its source timeline element through a stable anchor. A timeline element links back to its task, transition, or workflow run.

Keep graph structure as a graph projection, not a fake linear conversation. A user can see the workflow launch and outcome in the conversation, while opening the Workflow panel to inspect concurrent branches, token state, durations, resource samples, and retry history.

Use assistant-ui's command palette as an entry point for actions such as `Run workflow…`, `Create workflow from this conversation…`, and `Open workflow runs`. The palette command's stable ID routes to a UI handler. The handler opens a parameter/review dialog or sends the authenticated server command. It does not directly write database records, fire Petri transitions, or invent lifecycle events. The server's accepted event stream updates the UI.

For a published template with no parameters, a palette action may open a confirmation dialog. Starting execution should require an explicit user action unless the workflow's policy explicitly authorizes automatic start. For parameterized workflows, collect typed values in a form generated from the template schema. Validate client-side for feedback and repeat all validation server-side.

## 9. Template, profile, and executor routing

### 9.1 Workflow templates are first-class records

Introduce first-class `workflow_templates` and `workflow_template_revisions` tables with `(workflow_template_id, revision)` uniqueness. A revision has a stable ID, schema version, graph payload or normalized graph rows, parameter schema, registered executor references and versions, required capabilities, approval/resource policy, provenance, content hash, and publication status. `workflow_runs` stores the resolved `workflow_template_revision_id` and hash. Do not overload the existing `workflows` table if it remains the per-run graph/projection record. Add normalized `workflow_tokens`, `transition_executions`, `tasks`, and `tool_calls` tables with explicit foreign keys to the workflow run and parent records. Keep `workflow_events` append-only and uniquely sequenced per workflow run.

The workflow run stores the exact template revision ID/hash and immutable parameter snapshot. Secret values are references to server-side secret records, not plaintext in template JSON or event payloads.

### 9.2 Profiles choose execution configuration, not graph semantics

Keep ACP coding profiles distinct from workflow definitions. For the first vertical slice, expose `Run workflow…` in the palette and explicit workflow UI; do not imply that an existing ACP profile selector already launches a workflow.

If a workflow becomes a selectable profile preset, model a tagged executor target such as `executor = acp(agent_id)` or `executor = workflow(template_id, revision_policy)`. A workflow template may itself invoke multiple ACP profiles on different transitions. Therefore a workflow profile must not imply one ACP session for the entire graph.

A transition that uses an ACP agent pins its profile revision and policy snapshot. ACP session identity should include the provider/agent and any profile configuration dimensions that affect session compatibility, plus conversation branch and workspace binding. Two profiles pointing to the same agent may share a provider session only if Raxor can prove that their model/instructions/tool/policy configuration is compatible and the user-visible session semantics remain clear. Otherwise create distinct ACP session records. A different provider's ACP session never inherits hidden context just because conversation messages are shared.

### 9.3 Executor contract

Define a Raxor-owned trait/API before porting RIGA internals. Separate registered deterministic handlers from asynchronous semantic task executors. Keep `raxor-workflow` dependency-light and limited to typed graph/template validation, marking/reducer logic, join rules, and event payloads. Put `TaskExecutor`, `ToolExecutor`, `ResourceMonitor`, and `UsageRecorder` contracts in a new `raxor-execution` crate with serializable boundary types and no UI/database ownership. The server implements adapters and connects contracts to stores, ACP, worker loops, approvals, and OS telemetry.

`TaskExecutor` supports start, cursor-based attach, cancel, inspect, and gate resumption. It receives an immutable task context with task/run/conversation IDs, selected profile revision, workspace/worktree, capabilities, gate identity, resource request, deadline, and idempotency context. Executor events have a stable cursor and replay semantics.

Conceptual Rust interface:

```rust
#[async_trait]
pub trait TaskExecutor: Send + Sync {
    async fn start(&self, request: TaskRequest) -> Result<TaskHandle, ExecutorError>;
    async fn attach(&self, handle: TaskHandle, after: Option<ExecutorCursor>) -> Result<TaskStream, ExecutorError>;
    async fn cancel(&self, handle: TaskHandle, reason: CancelReason) -> Result<(), ExecutorError>;
    async fn inspect(&self, handle: TaskHandle) -> Result<TaskStatus, ExecutorError>;
    async fn resume_gate(&self, handle: TaskHandle, gate_id: GateId, decision: GateDecision) -> Result<(), ExecutorError>;
}
```

The Raxor server persists and authorizes a gate decision before calling `resume_gate`; the executor cannot approve its own request. The resumed event stream continues the same task and transition attempt. If an adapter cannot resume a live in-memory operation after a process restart, `attach` must rehydrate from its durable handle or report a typed recoverable/unknown state; it must not silently restart the side effect. Deterministic handlers use a separate `DeterministicHandler::execute(input, context)` contract and return schema-validated output or a typed failure. Their effect class determines whether a handler is replay-safe, idempotent, or requires an effect-intent/reconciliation record.

The actual types must be serializable and durable at the boundary. An executor-private checkpoint may be stored as an opaque, versioned reference. Raxor's `task_id` and lifecycle are canonical; provider session IDs and executor checkpoints are adapter data. The first adapter may wrap RIGA or ACP. OpenCode and Copilot remain ACP profiles where available; there is no requirement to make RIGA's provider abstraction the only backend.

## 10. RIGA capability transfer plan

RIGA is a source repository at baseline `7f0bc6e`, not a dependency that Raxor should import wholesale. Before moving code, establish ownership, license/provenance, API boundaries, test coverage, and behavior equivalence. Preserve attribution and upstream origin for copied or adapted modules. Prefer an adapter or a small extracted crate with explicit ownership over copying large modules into `raxor-server`.

### 10.1 Candidate capabilities

| RIGA capability | Raxor treatment | Reason |
|---|---|---|
| Provider request/tool-call loop and structured tool dispatch | Adapt behind `TaskExecutor` / `ToolExecutor` only when ACP does not already provide the capability; preserve provider-specific implementation in an adapter | Reuse implementation knowledge while preventing a second canonical run model |
| Subagent dispatch, specialized agent profiles, bounded nesting, parallel siblings, child cancellation | Port semantics selectively into workflow child tasks and/or ACP task adapters | Directly relevant to bounded workflow fan-out and per-task identity; map parent/child, policy and failure to Raxor records |
| Tool allowlists and read-only vs mutating profile boundaries | Reuse as inputs to Raxor policy evaluation, not as an independent authorization source | Raxor approvals and capability grants must remain authoritative |
| Session/profile/history behavior | Adapt only the protocol/runtime ideas; do not import RIGA session-store ownership | Raxor already has conversation, message, branch, ACP session, profile and replay records |
| Per-request token usage records with source classification and pagination | Reuse the field semantics and accounting completeness rules; persist in Raxor's usage/event tables linked to task/run | RIGA distinguishes provider-reported, tokenizer-counted, and estimated usage; Raxor must preserve the source and avoid invented totals |
| Local GGUF model fitting to free GPU memory with CPU fallback and safety margin | Reuse as a local-model adapter/planner input after audit and platform tests | Useful load-time admission behavior, but not general task telemetry or schedule optimization |
| RIGA UI, JSON secure store, app/session identity, provider configuration store | Do not import as Raxor core | Duplicates Raxor UI, auth, persistence, profile, conversation and policy systems |
| RIGA task elapsed values currently emitted as zero | Do not port as measurement implementation | Replace with real lifecycle timing and unknown-aware measurement semantics |

RIGA's tool loop and subagent code may be tightly coupled to its WebSocket protocol, `Scenario`, internal events, and profile catalog. Do not lift a module merely because it compiles. First capture behavior in contract tests, then define the Raxor boundary and port or wrap the smallest cohesive unit.

### 10.2 RIGA migration waves

#### Wave R0 — Inventory, legal/provenance, and contract freeze

- Record exact RIGA commit, license, module provenance, dependencies, and current test coverage.
- Inventory provider adapters, tools, subagent dispatch, cancellation, workspace access, session/history, usage, local-model loading, and persistence.
- Define Raxor `TaskExecutor`, `ToolExecutor`, `ResourceMonitor`, and `UsageRecorder` contracts before moving code.
- Add adapter contract tests for start, event order, timeout, cancellation, failure, retry request, child tasks, tool result, usage, and resume/attach.
- Mark each candidate as reuse, wrap, adapt, or rewrite. No bulk copy or new cross-repository dependency in this wave.

**Exit criteria:** contracts compile; at least the fake executor passes lifecycle tests; every candidate module has an owner and decision; no RIGA state-store type is used as a Raxor primary key or canonical state.

#### Wave R1 — Headless agent executor adapter

**Status: implemented** (`crates/raxor-server/src/acp_executor.rs`;
workflow `raxor.agent_task` routes through the adapter; fake-ACP
lifecycle tests + pilot suite green; real-agent smoke still owed —
only the fake ACP agent has run through it).

- Implement one headless Raxor executor adapter against an existing ACP path first. Add a RIGA adapter only for capabilities ACP lacks or for a local/provider mode Raxor explicitly wants.
- Normalize RIGA/Raxor task lifecycle into Raxor task events without losing provider IDs, tool IDs, profile revision, or error metadata.
- Preserve Raxor approval/elicitation gates, workspace binding, and cancellation semantics. An adapter may request a gate but may not approve itself.
- Support attach/resume only when the provider advertises a compatible protocol capability; otherwise emit a clearly labelled history-seeded/new-session result.
- Keep agent execution inside a persistent local Raxor server/worker. Do not run long-lived ACP subprocesses in a static frontend host.

**Exit criteria:** a fake ACP executor and one chosen real-agent smoke test can start, stream, cancel, reconnect, and complete one task; failures do not corrupt Raxor history; RIGA UI/state persistence is not imported.

#### Wave R2 — Tool and subagent parity

**Status: implemented** (new crate `crates/raxor-agent`, no RIGA
crate dependency; RIGA code copied/adapted with provenance
headers — task tree, tool policy/profiles/allowlists, bounded
concurrent dispatch with join policies; `raxor.subagent_dispatch`
workflow handler + agent-task profile/read-only/allowlist policy
enforcement; snapshot anchors + UI task/tool/transition
navigation. Fake-ACP integration + dispatcher/policy unit tests;
real-agent smoke still owed).

- Add normalized `Task` and `ToolCall` records, parent-child relationships, stable idempotency keys where applicable, and event correlations.
- Port bounded concurrent subagent dispatch selectively. Each child has its own task ID, executor/profile revision, tool allowlist, workspace policy, timeout, status, token usage and result artifact references.
- Enforce a configurable maximum depth and child count. Propagate cancellation to all active descendants. Preserve child failures in parent outcomes and support declared join policy.
- Map RIGA tool profiles into Raxor capability policy. Raxor authorization, approvals, grants and audit remain the source of truth.
- Provide a bridge from normalized records to assistant-ui message parts. Avoid duplicating the same tool execution as separate RIGA and Raxor calls.

**Exit criteria:** tests cover parallel child success, one-child failure under each supported join policy, max-depth rejection, cancellation propagation, read-only tool denial of writes, and approval-gated mutation. UI anchors navigate between child task, tool part and Petri transition.

#### Wave R3 — Usage accounting and run history bridge

**Status: implemented** (`crates/raxor-execution/src/usage.rs`
adapted from RIGA `usage.rs` with provenance; migration `0014`
`usage_records` + ACP-snapshot backfill; `POST/GET
/api/v1/usage-records`; run snapshot + conversation usage embed
stats/reconciliation. Delta records sum, snapshot records
(ACP `usage_update`) never sum — latest snapshot only. RIGA
session history is not imported; only explicit export/import
(R6) moves history.)

- Reuse the RIGA usage model's request order, provider/model/API identity, input/output/cached token values, budgets, and accounting source (`provider_reported`, `tokenizer_counted`, `estimated`).
- Persist usage in Raxor tables/events keyed to task and run. Preserve request-level records and completeness flags; do not sum provider snapshots as deltas unless the adapter contract defines delta semantics.
- Link imported/adapted RIGA session history only through explicit import/migration tooling. A normal ACP profile switch does not silently import another provider's private session history.
- Keep Raxor conversation messages canonical for rendered thread history and Raxor task/events canonical for workflow execution.

**Exit criteria:** duplicate usage events are idempotent; partial/missing usage remains marked incomplete; per-task, per-run, per-workflow and per-conversation views reconcile; provider and RIGA test fixtures produce equivalent normalized results.

#### Wave R4 — Correct task timing and telemetry

**Status: implemented** (`crates/raxor-execution/src/timing.rs`
monotonic+`processEpoch`, overlap-preserving rollups, critical
path; `resource.rs` §11.2 caps/rollups/compaction;
`local_model.rs` GGUF fit adapted from RIGA with provenance;
server `OsResourceMonitor` macOS `ps`/`vm_stat` + Linux procfs,
scopes `server_process`/`child_pid_tree`/`host_system`, unknown =
`None` never zero; migration `0015`; sampler at handler
start/interval/end; snapshot `timing` + `resources`. GPU/VRAM
sensors are unsupported on this backend and report unknown.
macOS sampling code is parser-tested but not run on macOS in
this wave.)

- Measure task and transition start/end with monotonic clocks in the process executing the work. Persist wall-clock timestamps for audit and monotonic elapsed duration for measurement.
- Record queue wait, execution time, approval wait, retry delay, and end-to-end critical path separately. Do not report parent elapsed as the sum of overlapping child elapsed times.
- Add an optional `ResourceMonitor` that samples process CPU time/utilization, RSS/peak RSS, available system memory, GPU/VRAM utilization/availability when supported, and model load state. Record sampling source, timestamp, units, process scope, and validity. For ACP subprocesses, attribute metrics to `child_pid_tree` only when Raxor can safely identify and sample the process tree. Remote ACP/provider process metrics remain unknown unless the provider reports them. Never label the Raxor server's process RSS as the agent task's RSS.
- Preserve `null`/unknown for unsupported sensors and stale samples. Do not use zero to mean not measured.
- Adapt RIGA's local GGUF load-time GPU fit as a specific local-model preflight implementation. Keep its safety margin configurable and platform/backend-specific; do not treat it as a general resource scheduler.

**Exit criteria:** deterministic test clock validates timing and overlap rollups; fake resource monitor validates sampling and unknown propagation; a local-model test demonstrates admission/fallback without claiming per-task GPU use if the backend cannot report it.

#### Wave R5 — Resource-aware admission and plan refinement

**Status: implemented** (template `resources` per transition +
`resource_policy` hard limits; `crates/raxor-execution/src/admission.rs`
pure explainable evaluator; migration `0016` persisted decisions
with inputs/estimator version; run-level preflight at create +
per-transition gate queue/reject/require-user-decision; estimator
>=20 samples, confidence-gated, never overrides hard limits;
audited override endpoint + create-time override reason. VRAM
capacity is unknown without an operator declaration, so declared
VRAM requests require a user decision by default.)

- Allow templates and transitions to declare resource requests/limits: CPU class, memory estimate, GPU/VRAM estimate, model/provider constraints, concurrency, timeout, and priority.
- Preflight against live capacity and configured policy before launching expensive tasks. Outcomes are `admit`, `queue`, `reject`, or `require_user_decision`, each with a recorded reason.
- Use historical measurements by executor/profile/model/task class to refine estimates only when sample count and confidence meet configured thresholds. Record which estimator revision informed a decision.
- Never let a low-confidence estimate override a hard user-declared limit or capability policy. Keep a manual override auditable and permission-gated.
- Add scheduler controls only after task IDs, timing and resource events are reliable. Begin with bounded concurrency and queue/admission; defer speculative auto-optimization.

**Exit criteria:** tests cover under-capacity queue/reject, stale telemetry, unknown telemetry, estimate confidence, user hard limits, and replay determinism. Admission decisions are explainable from persisted inputs.

#### Wave R6 — Remove duplicate execution paths and publish migration guidance

**Status: implemented** (`docs/MIGRATION.md` parity/migration
guidance; workflows on by default with `RAXOR_WORKFLOWS=0` kill
switch still 404 + UI hidden; template/run export-import
`raxor.workflow-{template,run}-export/v1` with redaction,
content-hash verification, idempotent read-only historical run
import, no effect replay; UI telemetry panel for usage/timing/
resources/admission with audited override + export download.
Deterministic handlers run without RIGA/external agent; ACP
executor path is exercised with the fake ACP agent — a live
third-party agent smoke remains an operator check, not claimed.)

- Compare Raxor adapter behavior with the source RIGA implementation and close parity gaps through tests, not by keeping two authoritative histories.
- Deprecate only RIGA features that have Raxor-owned equivalents and a documented data migration or compatibility path.
- Keep executor adapters modular. The deterministic engine must run with the fake executor even when RIGA or any external coding agent is unavailable.
- Document configuration, session mapping, recovery guarantees, supported metrics, and known telemetry limitations.

**Exit criteria:** representative workflows run through deterministic handlers and at least one ACP coding-agent executor; Raxor DB/events survive restart; old ordinary ACP conversations continue; removing an adapter does not invalidate published workflow definitions without an explicit migration/version change.

## 11. Measurement and resource planning

### 11.1 Required timing model

Each transition execution and task records:

- `created_at`, `queued_at`, `started_at`, `completed_at` or `failed_at` as UTC wall-clock timestamps;
- `queue_wait_ms`, `execution_elapsed_ms`, and `total_elapsed_ms` derived from monotonic timestamps where measured in one process;
- approval/elicitation wait start and end;
- retry attempt and retry delay;
- parent task/transition and dependency IDs;
- clock source and measurement quality.

A restarted process cannot subtract monotonic values from a prior process epoch. Before restart, persist finalized elapsed duration to date. After restart, start a new measurement segment and record recovery downtime separately. Keep timestamps at sufficient precision for short tasks, and use duration types/units explicitly.

For rollups, expose at least:

- **Wall-clock workflow duration:** run completion minus accepted start, including waits unless a view explicitly excludes them.
- **Active execution duration:** measured task execution intervals, with overlap preserved rather than summed as wall-clock.
- **Queue and human wait:** separately accumulated waiting intervals.
- **Critical path:** longest dependency path using recorded intervals; if dependency/order is inferred rather than explicit, label the result estimated.
- **Total work:** sum of task CPU time or execution duration where semantically valid, labelled as work rather than elapsed wall time.
- **Resource peak and integral:** peak CPU/RSS/GPU usage and sampled resource-time where sampling cadence supports it.

Do not claim transition-level duration from UI message timestamps alone when the provider only reports a final message time. Record timing provenance (`server_measured`, `provider_reported`, `inferred`) and confidence.

### 11.2 Resource sample contract

A resource sample includes `task_id`, `run_id`, `workflow_run_id`, `process_scope` (`server_process`, `child_pid_tree`, or `host_system`), host/process/container identity where available, metric name, numeric value, unit, sample timestamp, source, validity/staleness, and optional parent process identity. `server_process` and `host_system` samples describe the environment and are not attributed as per-agent-task consumption. `child_pid_tree` samples are task-attributable only when the worker can identify the complete relevant tree; incomplete trees carry an explicit partial-coverage flag. Remote ACP subprocesses report unknown local process metrics unless their host agent supplies them through a validated telemetry contract.

Default sampling interval is 2 seconds; deployments may configure 1–5 seconds. Store at most 300 raw samples per task. After that cap, continue sampling into one-minute rollup buckets containing count, first/last timestamp, min, max, weighted average, and sample-quality flags. Keep minute buckets for the most recent 24 hours, then compact older buckets into hourly rollups; retain hourly rollups for at most 30 days, after which compact them into a per-task final summary. Raw samples may be pruned only after their rollup is committed. These caps bound storage even for a long-running task. Resource samples are telemetry, not workflow lifecycle events; do not append a `workflow_events` row for every sample. Expose retention and sampling settings in server configuration and test that long tasks have bounded storage.

Separate **request**, **limit**, **observed value**, and **estimate**. A workflow's `resource_policy_json` is not itself an observation. Resource telemetry unavailable on a host is explicitly unavailable; it must not prevent workflows that have no resource constraint unless policy requires the metric.

### 11.3 Planner behavior

The first planner is a policy-aware admission controller, not a self-modifying autonomous scheduler. It evaluates declared resource requirements against current capacity, active leases, concurrency slots, and configured policy. It returns an explainable decision and records the inputs.

Historical task measurements can improve estimates. Estimates are keyed by a stable task class and relevant execution dimensions, such as provider, model, profile revision family, workspace class, and input size bucket. Avoid mixing unlike workloads. Publish estimator version and sample count. Low-confidence estimates may inform queue ordering but cannot exceed hard limits or silently change model/provider selection.

## 12. Durable effects, retries, timeout, and recovery

Use Raxor's existing effect and lease/fencing foundation as the persistence layer for real execution. Before invoking a deterministic handler, external tool, model provider, or ACP task, record the attempt and effect intent. A unique idempotency key identifies the logical effect; retry attempt is separately recorded. The outcome stores normalized result or error, provider correlation ID, timestamps, and measurement references.

Retry policy belongs to the immutable workflow revision and is bounded by attempt count, eligible error classes, exponential backoff/jitter, total deadline, and side-effect policy. Deterministic validation, authorization denial, unsupported capability, invalid template, and malformed inputs are non-retryable by default. An external effect with unknown outcome does not retry automatically unless the provider supports idempotent replay or status lookup.

On server startup, reconcile expired leases and incomplete effect intents. Classify each as safely retryable, queryable, waiting for user, or unknown. Record reconciliation decisions. Never infer success from the absence of a failure event.

Timeouts are end-to-end deadlines passed through transition, task, provider request, and child task. On deadline, request cancellation where supported, record `TaskTimedOut`, and apply the declared failure path. A timeout cannot claim that an external process stopped unless the adapter confirms it or the process is terminated and observed.

Approvals and elicitations continue using Raxor's durable gate model. Persist the gate before interrupting the user flow. Resume the same task/transition attempt after a decision; do not create a duplicate user prompt or duplicate effect. A denied gate follows the workflow's declared denial path.

## 13. Security and policy

- Template authoring and execution require separate authorization. A user allowed to run a published template is not automatically allowed to publish or modify it.
- Validate template schema, graph bounds, parameter values, executor registry membership, and secret references server-side.
- Never execute code or shell text from an imported conversation or template field without an explicit registered executor and applicable approval.
- Workspace and worktree identity are pinned to the run and propagated to all child tasks. Path validation, symlink handling, network policy, and grants remain in the Raxor server.
- Each tool/task receives the minimum capability set required by the template and profile. A read-only subagent cannot acquire write/shell access through prompt instructions.
- Approval requests bind to conversation, workflow run, transition attempt, task, tool call, target, workspace, policy revision, and idempotency identity.
- Event logs redact credentials and avoid storing unnecessary prompt/source content. Large or sensitive data is stored as access-controlled artifacts with hashes and references.
- Apply limits for template size, event rate, graph fan-out, child depth, execution time, memory, output size, and retries.

### 13.1 Workspace file handlers and workflow profiles (implemented)

- `builtin.latest_file` and `builtin.read_first_line` are read-only,
  `local_idempotent` handlers dispatched by the server against the
  workflow run's bound workspace/worktree root. **The workspace
  binding is the authorization grant**: the user bound that workspace
  to the conversation/run, and the handlers may only read inside its
  canonical root — no separate capability grant or approval gate is
  consulted, because nothing is mutated. `..` escapes and symlink
  escapes are rejected, symlinked directories are never descended, a
  missing binding is a typed `validation` failure (never a fallback
  to the lake dir or process cwd), directory scans are entry-capped,
  and the first line is capped at 8192 chars (`truncated` flags more).
  `latest_file` takes `directory` (workspace-relative, default `"."`)
  and `recursive` (default `false`) from args, else params, else the
  input token, and outputs `{path, name, modified_at_ms, size}`
  (latest mtime, ties by smallest relative path).
  `read_first_line` takes `path` from args, else the input token,
  else params, and outputs `{path, first_line, truncated}`.
- Profiles carry `executor_kind` (`acp` default | `workflow`),
  `workflow_revision_policy` (`latest` default | `pinned`), and
  `workflow_template_revision_id` (migration 0017). `acp` requires
  `agent_id`; `workflow` requires `workflow_template_id` (agent may
  be `''`), and `pinned` requires the revision id. Legacy rows stay
  `acp` — workflow execution is never inferred from
  `workflow_template_id` alone (§14.8).
- `POST /api/v1/profiles/{id}/run-workflow`
  `{conversation_id, workspace_id?, worktree_id?, params?, prompt?}`
  launches through the same §8.1 idempotent run creation as
  `POST /workflow-runs` (`Idempotency-Key` passed through when sent,
  generated when absent). Workspace/worktree default from the
  conversation binding. Prompt text maps to `params.prompt` when the
  template declares a string `prompt` param, otherwise it is stored
  on the `WorkflowRunCreated` event. Missing required params fail
  400 listing each `param_required` error. The response is the
  workflow run plus `profile_id`, `profile_revision`,
  `executor_kind`, `prompt`, and `prompt_mapped_to_param`.
- Sending a chat prompt with a workflow profile (AG-UI
  `forwardedProps.profileId`, optional `workflowParams`) launches
  the workflow instead of an ACP session, waits bounded (120s), and
  streams the result as assistant text (`CUSTOM raxor.workflow.run`
  carries the workflow run id; user/assistant messages and the
  provider-run row persist, `runs.workflow_run_id` links them).
- Seeded example (workflows on): system-owned template
  `latest-file-first-row` published revision 1
  (`latest_file -> read_first_line`, params `directory="."`,
  `recursive=false`) and profile `workflow-latest-file`
  ("Workflow · Latest file first row"). System templates are
  readable/launchable by every owner but not mutable by them.
  The conversation-conversion compiler emits the same deterministic
  chain (no review flags) when a prompt asks for the first
  row/line of the latest/last/newest file, inferring the
  `directory`/`recursive` param defaults from the prompt.

### 13.2 Git handler registry + script handlers (implemented)

Transitions may run Python/TypeScript/Bash script handlers from a
git handler registry (docs/HANDLER-REGISTRY.md), pinned per
published revision to registry + version + commit + source hash
and executed from the stored DB snapshot, never a working tree.
The local registry (`$RAXOR_LAKE_DIR/handlers-repo`) is seeded and
auto-confirmed; remote repos activate only after pending-diff
confirmation; local↔remote sync is explicit push/merge with
handler-path conflict resolution, never automatic. Mutating,
workspace-write, or external handlers cross the durable approval
gate. Declared network permission is recorded, not OS-enforced in
v1 (no netns/seccomp sandbox) — see the sandbox-limits section of
HANDLER-REGISTRY.md before trusting a handler repo.


## 14. Rollout and compatibility

1. Keep current ACP chat runs on the existing path while shared event/task contracts and tests are introduced.
2. Keep the current run-to-Petri projection available. Add an explicit discriminator between `projection` and `executable` workflow types so the UI and APIs do not confuse the two.
3. Introduce workflow templates and a deterministic fake executor before routing user workflows to real ACP or tools.
4. Add an authenticated start command and palette entry after server-side validation and idempotency are in place.
5. Enable workflow execution behind a server feature flag for local development and test fixtures. With the flag disabled, workflow-template and executable-workflow endpoints return 404 and the UI hides `Run workflow…` and `Create workflow from this conversation…`. Existing projection/snapshot endpoints remain available. The flag must not bypass schema, permissions, or persistence.
6. Pilot one small workflow: deterministic input validation → one deterministic transform → one ACP agent task → output artifact and completion. Include a failure, retry, cancel, approval, and restart test.
7. Expand RIGA-derived tool/subagent and resource features only as their migration waves pass.
8. Preserve existing schema and API compatibility through migrations. Existing `workflow_template_id` profile values remain inert until a specific migration enables tagged executor routing. Do not infer workflow execution from legacy profile rows.
9. Once adopted, update `docs/ADR.md` E7, `docs/WAVES.md`, `docs/DECISIONS.md`, OpenAPI, and the Petri mapping document. Mark projection-only as the historical baseline and link to this ADR.

## 15. Acceptance criteria

Acceptance is staged; later resource-planning criteria do not block the first deterministic slice.

**Slice 1 — deterministic-only workflow launch:**

1. A published template starts with no LLM call and is pinned to an immutable revision/hash.
2. Invalid parameters, graph references, handler versions, permissions, and configured resource constraints fail before any effect runs, with typed error details.
3. Idempotency behavior is enforced: same actor/command/key and request hash returns the existing workflow run; a different hash returns 409.
4. A deterministic-only workflow has a `workflow_runs` row and no fabricated ACP `runs` or session row.
5. Event sequence and materialized token/transition state commit atomically and survive concurrent worker tests.
6. Feature-flag-off API and UI behavior matches §14.
7. A deterministic fake executor/handler makes CI reproducible; existing ordinary ACP conversations and projection-only Petri views remain intact.

**Pilot — one ACP task and recoverable gates:**

8. An agent transition pins the selected ACP profile revision and session record. The transmitted context matches its declared policy.
9. Tool calls, approvals, artifacts, and workflow transitions have stable cross-links and survive reload and server restart.
10. Approval and elicitation decisions resume the correct waiting attempt once; denial follows the declared branch.
11. Retries preserve prior attempts. Unknown external effects require reconciliation and are not blindly replayed.
12. Cancellation is durable and propagates to active children. The UI distinguishes cancellation requested from cancellation confirmed.
13. Conversation conversion records the exact source scope and hash, produces a draft, validates it, and requires explicit publication before execution.

**Wave R2 — tool/subagent parity:**

14. Child-task tests cover parallel success, join failure policies, max-depth rejection, cancellation propagation, read-only denial of mutation, and approval-gated side effects.
15. The graph and history UI navigate between task, tool-call part, approval, artifact, and transition anchors without duplicating execution records.

**Wave R4 — honest measurements:**

16. Concurrent branches report wall time, task work, queue/human wait, and critical path without summing overlapping intervals as wall time.
17. Timing uses same-process monotonic measurements guarded by `processEpoch`; cross-epoch subtraction is rejected.
18. Missing or partial usage/resource telemetry remains unknown/incomplete. Tests reject fabricated zero-as-unknown values. Process scopes cannot be misattributed.

**Wave R5 — resource admission:**

19. Admission decisions are explainable and reproducible from persisted capacity, policy, request, estimator version, and confidence inputs.
20. Tests cover under-capacity queue/reject, stale/unknown telemetry, hard limits, confidence thresholds, and manual override audit.

## 16. Alternatives considered

### Keep Petri permanently projection-only

This avoids execution-engine complexity and preserves the shipped simplicity. It does not satisfy the requirement to formalize repeated procedures, skip unnecessary model calls, or use measured execution to plan tasks. This ADR reopens the previous decision for a bounded deterministic path rather than removing observability projections.

### Make the coding agent execute the entire workflow

This is easy to start but makes deterministic steps depend on agent interpretation, adds avoidable model calls, and weakens replay/recovery. Keep the agent as a semantic executor for selected transitions, not the workflow scheduler.

### Build a new Raxor harness from scratch and discard RIGA

This protects Raxor's architecture but may duplicate useful tool, subagent, usage, provider and local-model work. Use contract tests and selective adapters to avoid needless rewrites while refusing to import RIGA's state ownership wholesale.

### Make Raxor a thin UI over RIGA

This would entangle Raxor's conversation, workflow, event, approval, and artifact semantics with RIGA's current application model. RIGA does not currently provide the required deterministic Petri control plane, task timing, or general task-level resource telemetry. Keep Raxor as the control plane and RIGA-derived executors as optional implementation components.

### Use OpenCode or Copilot as the workflow engine

They remain useful coding agents and ACP executors. A coding agent's internal task planning is not a server-authoritative, replayable Petri workflow with deterministic effects, durable gates, resource admission, and Raxor-owned event history. Invoke them for agent transitions rather than making them own the graph scheduler.

### Add a separate Raxor Harness brand/product

This adds another UI, thread identity, history boundary, and product surface. The existing Raxor conversation UI, command palette, run panels, approvals, artifacts, and Petri projection can present workflows directly. Keep one Raxor product and distinct internal domain objects.

## 17. Open decisions before implementation beyond the first slice

1. Should workflow templates be authored in a graph editor, YAML/JSON, or both? The first release can publish from a validated form/imported draft without requiring a full graph editor.
2. What is the exact relationship between template owner, conversation owner, workspace policy, and shared templates?
3. How should secrets and user-supplied connector credentials be referenced in a portable template?
4. Which resource metrics are available and reliable on macOS, Linux, Windows, containerized workers, and remote ACP hosts?
5. What sample count/confidence is sufficient before historical measurement can influence admission or executor selection?
6. Should profiles support a tagged workflow executor in the first release, or should workflow launch remain a separate palette/UI action until template UX stabilizes? The default in this ADR is separate launch first.
7. Which RIGA modules, if any, should become independently versioned crates rather than Raxor-local adapters?
8. What is the compatibility policy for workflow schema versions and executor registry changes after a template has been published?
9. Is an external durable queue ever needed? E6 remains deferred until a hosted deployment requires it.

The v1 guard AST and mapping operators in §6.3 are fixed for the first executable schema. A richer expression language is post-v1 and requires a separate decision, versioning, sandbox, determinism, and resource bounds.

## 18. Repository implementation map

The following files and areas are the initial change map, not a requirement to rewrite all of them in the first wave:

- `crates/raxor-workflow/src/lib.rs`: typed template/runtime semantics, validation, reducer, join/overlay rules, and fake clock tests. Keep it independent of React, AG-UI, SQL, and executor I/O.
- `crates/raxor-execution/` (new): dependency-light serializable `TaskExecutor`, `ToolExecutor`, `DeterministicHandler`, `ResourceMonitor`, and `UsageRecorder` contracts, cursors, handles, and typed outcomes. Keep concrete storage and ACP adapters in `raxor-server`.
- `crates/raxor-server/src/bridge.rs`: ordinary ACP bridge and event conversion. Add an executor boundary without mixing deterministic workflow transitions into ACP session logic.
- `crates/raxor-server/src/routes.rs` and `lib.rs`: authenticated template/proposal/run APIs, parameter validation, start/cancel/retry/resolve commands, event/snapshot retrieval.
- `migrations/sqlite/` and `migrations/postgres/`: additive, paired schema migrations for `workflow_templates`, `workflow_template_revisions`, `workflow_runs`, `workflow_tokens`, `transition_executions`, `tasks`, `tool_calls`, expansion overlays, idempotency records, typed events and measurements. Enforce the transactional sequence counter and uniqueness constraints in both dialects. Maintain logical type parity.
- `packages/raxor-ui/src/RaxorChat.tsx`: assistant-ui command palette routes and workflow activity projection.
- `packages/raxor-ui/src/workflow.tsx`: keep the existing observability projection; extend it to render real workflow-run state distinctly from inferred historical projections.
- `docs/ADR.md`, `docs/DECISIONS.md`, `docs/WAVES.md`, and `docs/WORKFLOW-PETRI-MAP.md`: reconcile the explicit E7 reversal and annotate projected versus executed semantics.
- RIGA source `https://github.com/haymant/riga` at reviewed baseline `7f0bc6e`: use as an implementation reference for provider/tool/subagent patterns, token-usage semantics and local-model fit behavior. Port only through Raxor-owned tests and interfaces.

## 19. Decision summary for maintainers

Adopt Raxor as both the coding-agent workspace and the deterministic workflow harness. Keep its conversation, graph, and workflow-run models distinct but linked through typed IDs and events. Convert conversation history through a validated draft/publish boundary. Start workflows through a palette-backed UI command that the server validates and records. Execute deterministic Petri transitions in Raxor, call ACP agents only for semantic transitions, and reuse RIGA selectively behind an executor boundary. Add honest task timing and resource telemetry before using historical measurements to plan work.

## 20. Autonomous conversion: agent loop + publish-on-equivalence (Wave C, implemented)

Decision (LI, 2026-12-26): a converted workflow should not need
manual trial-and-error to trust. The autonomous loop is
convert -> dry-run the same pinned input in the sandbox (Wave B)
-> compare the output with the source chat -> repair within a
bound -> publish **only** on an equivalence pass, with evidence.

- Deterministic outputs compare **exact** (normalized text /
  canonical JSON, documented whitespace policy); `agent_task` /
  semantic output compares **fuzzy** via a designated direct-LLM
  judge profile (strict-JSON score + rationale, configurable
  threshold). Judge failure is inconclusive, never a pass. An
  ACP judge/reviser is not wired into the loop.
- Mocked/recorded dry-run steps are labelled **not proven** and
  block autonomous publish: replay proves wiring, not execution.
  External/non-idempotent steps therefore stay manual-publish
  until they can execute safely in a sandbox.
- Repairs are bounded (default 3, cap 5), deterministic first
  (param defaults, agent-profile repointing, effect-class
  downgrade correction), then a designated-profile reviser
  (Wave A tool loop restricted to readonly tools where
  available) whose revised template JSON is validated through
  the same untrusted-draft path as a manual revise. A proposed
  script handler is created as an uncommitted draft only; a
  revision referencing an unpinned handler is not applied — the
  blocker is reported for human review/commit/pin. No autonomous
  commit/pin/push of handlers, ever.
- Every iteration (dry-run id, pinned-input hash, compare
  scores, repair diffs) is recorded durably
  (`workflow_autonomous_conversions`, migration 0022) and the
  evidence is copied into the published revision provenance.
  Fail/inconclusive leaves the proposal unpublished with reasons
  and next actions; manual publish remains and warns without an
  equivalence pass.
- Progress is chat-mapped (convert/dry-run/compare/repair/
  publish tool steps) with an inspector evidence panel, beside
  the existing Publish / Dry run actions in the conversion
  inspector. Full reference: `docs/WORKFLOW-AUTONOMOUS.md`;
  verification: `docs/VERIFY.md` (Wave C section).
