# Decisions log

- 2026-12-25 Waves R3–R6 implemented (WORKFLOW-ADR §10): R3 usage
  accounting (delta/snapshot, reconcile, idempotent), R4 monotonic
  timing + resource telemetry + local-model preflight, R5
  resource-aware admission with persisted explainable decisions and
  audited overrides, R6 migration guidance (`docs/MIGRATION.md`),
  executable-run export/import, and **workflows on by default**
  (Pilot passed; `RAXOR_WORKFLOWS=0` remains the kill switch —
  endpoints 404, UI hides Run/Create, projection intact).

- 2026-12-25 WORKFLOW-ADR accepted (LI) — E7 REVERSED: Petri/workflow
  is no longer projection-only permanently. Deterministic executable
  workflows land as Slice 1 (docs/WORKFLOW-ADR.md §15.1-7) behind
  opt-in `RAXOR_WORKFLOWS=1` (off: endpoints 404, UI hides
  Run/Create workflow, projection intact). Defaults: JSON import +
  form publish, readonly xyflow viewer distinct from projection,
  per-owner templates/runs (no sharing), secrets as references only,
  separate palette launch (profiles do not dispatch workflows),
  handlers builtin.validate/map/join/copy_artifact +
  raxor.agent_task. The ACP-run Petri projection remains
  observability-only; E6 hosted world remains deferred.
- 2026-12-25 Workflow Pilot (§15.8-12) implemented behind the same
  flag: agent transitions pin profile revision + session record,
  transmit an explicit bounded context package (declared
  params/tokens/history only, secret references redacted), and
  cross-link child task/provider run/tool calls/gates/artifacts.
  Approval/elicitation decisions resume the same attempt once;
  denial follows the declared branch. Retries preserve attempts;
  unknown external effects park for explicit resolution
  (mark_failed/mark_completed/retry), never blind replay.
  Cancellation is durable, propagates to children, and the UI
  distinguishes requested from confirmed. Restart reconciliation
  (§12) classifies stale claims safely_retryable/queryable/
  waiting_for_user/unknown. Planning transitions may return child
  work validated against bounds into a GraphExpanded overlay;
  runtime graph is pinned revision ∪ overlays. Conversion (§15.13)
  implemented: ProposeWorkflowFromConversation with explicit
  prompt-unit/branch/selected scope persisted as ids + content
  hash, deterministic compiler (tool calls -> agent transitions
  with provenance, prompt -> params, reasoning/final accounted)
  plus untrusted LLM-draft validation, per-transition side-effect
  classification with retry/idempotency policy or review flag,
  readonly review UI, explicit publish to an immutable revision,
  proposal never executable, definition lifecycle events
  Proposed/Validated/Rejected/Published/Revised. RIGA Wave R0
  done: inventory + reuse/wrap/adapt/rewrite decisions in
  docs/RIGA-INVENTORY.md (RIGA 7f0bc6e, MIT Haymant, read-only,
  no bulk copy), contracts frozen in crates/raxor-execution
  (TaskExecutor/ToolExecutor/DeterministicHandler/
  ResourceMonitor/UsageRecorder, serializable, fake lifecycle
  contract tests). RIGA Wave R1 done: ACP executor adapter
  (`crates/raxor-server/src/acp_executor.rs`, TaskExecutor
  start/attach-cursor/cancel/inspect/resume_gate over the existing
  ACP path; workflow `raxor.agent_task` routes through it; gates
  persist server-side before resume_gate wakes the driver;
  workspace binding pinned from the run; fresh sessions labelled
  new/history-seeded, never claimed resumed; fake-ACP lifecycle
  tests + workflow pilot suite). RIGA Wave R2 done: new crate
  `crates/raxor-agent` (LI: no RIGA crates as dependencies;
  required RIGA code copied in with MIT Haymant attribution/
  provenance headers — kernel task tree, kernel tool policy,
  catalog agent profiles, ws allowlists + sibling-dispatch
  semantics; unknown-tool default inverted to fail closed).
  Bounded concurrent dispatch (depth/count/concurrency limits,
  cancellation propagation, all_or_nothing/collect_all/
  first_success joins) over the R1 ACP adapter via workflow
  handler `raxor.subagent_dispatch`; agent-task
  subagent_profile/read_only/tool_allowlist enforced server-side
  (read-only denial by policy, mutation approval-gated);
  normalized child task/tool records + snapshot anchors + UI
  task/tool/transition navigation (§15.14-15). RIGA waves R3-R6 /
  criteria R4/R5 are not claimed yet.

- 2026-12-24 Workspace model: reusable registered workspaces (host-scoped
  canonical root, UNIQUE(host_id, root_path)); conversations.primary_workspace_id
  + primary_worktree_id; per-conversation worktree under
  RAXOR_LAKE_DIR/worktrees/<workspace_id>/<worktree_id>; runs/approvals snapshot
  workspace_id+worktree_id; extend capability_grants (no workspace_grants);
  execution_hosts table; versioned policy_json v1.
- 2026-12-24 UI Option C: @raxor.ai/react headless on @ag-ui/client/@ag-ui/core,
  CopilotKit patterns/conventions for UI behavior unless they cannot fulfill
  RAXOR requirements (deviations recorded here). No @copilotkit/*, no Copilot
  Runtime, no assistant-ui.
- 2026-12-24 License MIT OR Apache-2.0. Single-tenant, owner_id reserved,
  scopes read/run/approve/admin, auth always on incl. local bootstrap.
- 2026-12-24 First real ACP agent Copilot CLI stdio; deterministic fake agent
  for CI; remote ACP behind same interface; live tunnel test env-gated.
- 2026-12-24 Petri: schema+reducer+projection+deterministic execution first.
- 2026-12-24 Approvals: durable before UI event; AG-UI interrupt+resume
  validated against REST decision (REST authoritative).
- 2026-12-24 AG-UI replay: same runId+eventCursor = attach/replay only.
- Pins verified 2026-12-24: agent-client-protocol =5.10.0 (crates.io, ACP
  stable v1, v2 behind unstable_protocol_v2 — not enabled), axum =0.8.9,
  sqlx =0.8.6, tokio =1.54.1; @ag-ui/client 1.0.7, @ag-ui/core 1.0.7,
  react 19.3.1, vite 8.4.5, typescript 7.1.2, pnpm 12.30.1 (via npx; pnpm not
  installed on build VM, packageManager pins it for CI/corepack hosts).
- ACP client capabilities: RAXOR advertises no fs/terminal client capabilities
  in v1; it relies on agent session/request_permission for approval gates.
  Containment binds RAXOR's own operations and permission requests the agent
  sends; a local agent subprocess runs with user OS privileges (honesty note).
- Postgres dialect: TEXT/INTEGER logical types identical to SQLite (no
  JSONB/TIMESTAMPTZ) so one sqlx Any-pool code path binds both dialects;
  JSON validated at app boundary. Revisit if PG-native querying is needed.
- RAXOR_LAKE_DIR/DATABASE_URL default to ./.raxor-lake for local first-run
  ergonomics (ADR said required; env overrides, hosted must set explicitly).
- Artifacts upload is multipart/form-data field `file` (100MiB default cap).
- 2026-12-24 npm scope correction (LI): org reserved is `raxor.ai`
  (npmjs.com/settings/raxor.ai/packages). Published packages are
  `@raxor.ai/react` and `@raxor.ai/ui` (CLI later renamed
  `@raxor.ai/cli`, see below), superseding the
  ADR's `@raxtor/*` scope. Internal dirs (packages/raxor-react,
  packages/raxor-ui-cli) and Rust crate names unchanged. Historical ADR /
  ADR-REVIEW copies retain original @raxtor wording.
- Resume streaming: after answering a parked permission, remaining ACP
  updates stream until 1.5s idle / 30s deadline (original prompt task
  completion is not directly observable on the resume path). Subscribe
  happens before answering so no updates are lost.
- CORS tightened (Wave A4, 2026-12-24): RAXOR_SERVER_PUBLIC_ORIGIN is a
  comma-separated exact-origin allowlist; when unset only loopback
  origins (localhost/127.0.0.1/::1, any port) are allowed for local
  dev. Never Any.
- Remote ACP (ws/http) implements the RFD/preview shape behind the stdio
  interface; live compatibility unverified until tunnel test runs.
- Tauri desktop excluded from pnpm workspace (built via tauri CLI/CI only).
- 2026-12-24 assistant-ui in app only (LI confirmed): @assistant-ui/react +
  react-ag-ui + react-markdown live only in apps/raxor-ui; published
  @raxor.ai/react stays headless (supersedes "no assistant-ui" above for the
  app surface). Component-by-component ADR mapping: docs/ASSISTANT-UI-ADR-MAP.md.
- PROPOSED (awaiting LI, not decided): ADR corrections from assistant-ui
  surface — record dictation + feedback as product features, branching/edit
  semantics, elicitation/option-list durable gates, generative-UI allowlist,
  mention/slash semantics + command registry, i18n/RTL scope, message queue
  vs steer, reasoning retention. See ASSISTANT-UI-ADR-MAP.md §3.
- 2026-12-24 library split (LI): main app moved from apps/raxor-ui into
  publishable @raxor.ai/ui (packages/raxor-ui) — <RaxorChat agentId
  className serverUrl apiKey theme/> CopilotKit-style, styles.css export,
  panels/elements composable exports, assistant-ui/xyflow/lucide deps in
  the library. @raxor.ai/react stays headless (Option C). Web app is a
  thin shell (~20 lines: env/theme param + mount); Tauri desktop already
  wraps the web dist, so it inherits the same component. Supersedes
  "assistant-ui in app only" above (now: in @raxor.ai/ui only). Publish
  still needs LI npm auth; verify with npm pack --dry-run.
- 2026-12-24 shell UX (LI): tiny 36px header, icon buttons with tooltips,
  left panel is a resizable draggable dialog invoked from the header
  (push layout desktop, overlay drawer <=900px, width persisted),
  conversation name double-click editable (PATCH /conversations/{id}
  title; existing endpoint, no server change).
- 2026-12-24 shell redesign (LI, supersedes panel/drawer above): left
  sidebar removed completely; chat is full-width always. Each former
  panel card (ACP service, conversations, workspace, agent, capability
  grants, runs, workflow, artifacts, session activity) is an
  independent popup dialog invoked from its own header icon button:
  draggable by title bar, corner-resizable, close/Esc-topmost,
  multiple open with bring-to-front z-order, geometry persisted per
  dialog (localStorage), cascade defaults, viewport-clamped.
  `defaultOpenDialogs` prop (default ["connection"], auto-closes on
  connect); `defaultPanelOpen` deprecated.
- 2026-12-24 E9 ACP load/resume + v2 gating: restart-continue reattaches
  the durable acp_session_id capability-gated — session/resume
  (sessionCapabilities.resume) preferred (no history replay), then
  session/load (loadSession; replay folded into session state only,
  never re-persisted as messages), then session/new; agent errors fall
  through with reasons in the negotiation record (acp_sessions
  protocol_revision + state_json acp.negotiation: requested/negotiated
  version, v2-preview flag, load/resume advertisement, setup path,
  fallbacks). Cwd mismatch never resumes. RAXOR_ACP_V2=1 is a preview
  opt-in recorded in that record only: the bridge offers and accepts
  the v1 wire only and rejects a v2 initialize answer — no fake v2
  wire. SDK v2 schema (unstable_protocol_v2) is compile-checked behind
  raxor-protocol's acp-v2-preview cargo feature (default off, unwired);
  a real v2 bridge needs its own wave behind negotiation.
- 2026-12-24 CLI name (LI): CLI becomes `@raxor.ai/cli` (bin
  `raxor-cli`, `npx @raxor.ai/cli`); component library keeps
  `@raxor.ai/ui`. Resolves WAVES A2; publish workflow publishes
  react + ui + cli. First publish still needs LI npm auth.
- 2026-12-24 Petri completeness + readonly version (LI): initial
  prompt = user source place -> Prompt transition -> context v0;
  reasoning = transition fanning plan arcs to tool transitions;
  final response = complete transition -> done/answer token; all
  click-scroll to history. Prompt filter dropdown (Latest / All
  forest / #n) in workflow title bar, persisted per conversation;
  forest = concise subnets (latest 6) sharing source places.
  **Context version = state-changing writes only**: readonly
  enrich/observe return to the same context place/version
  (test-arc pair), incorporated sources append to provenance;
  reasoning/response/final likewise provenance/answer, no bump.
- 2026-12-24 WAVES defaults accepted (LI): group 1 built as proposed —
  B1 queue-while-streaming (chips + cancel + in-order auto-send; steer
  only if an agent advertises it — ACP as negotiated advertises no
  steer capability / mid-prompt inject, so no steer control), B3
  LaTeX on (remark-math + rehype-katex, lazy, assistant text only,
  raw HTML stays sanitized), E8 dir="auto" on message/composer (no
  i18n framework for v1), C5 effort only via agent config options +
  guardrail-severity notice rendering, C6 approval gate unchanged +
  read-only per-file diff expansion in the card.
- 2026-12-24 WAVES defaults accepted (LI): group 2 built as proposed —
  B6 record-only usage ledger (`usage_events`, used/size/cost exactly
  as reported, no pricing table; totals never sum snapshots — latest
  occupancy + per-run cost deltas), B7 per-owner prompt library
  (owner = API-key id, no sharing; ⌘K composer insert), D4 read-only
  bound-root-checked cached git-status endpoint (projection prefers
  it, derived fallback), D6 profile/policy editor dialog (profile
  edits run scope, policy edits approve scope, both new revisions;
  API-key admin stays CLI/REST, UI read-only ids/scopes/expiry, admin
  key never in browser storage/network).
- 2026-12-24 WAVES defaults accepted (LI): group 3 B8 built as
  proposed — citations are producer-sent only. Contract:
  `raxor.sources` v1 data part (`{version:1, sources:[{id?, title,
  url?, publisher?, snippet?, publishedAt?}]}`), emitted by an agent
  as ACP `session/update` `{sessionUpdate:"raxor_data_part",
  name:"raxor.sources", data}` or by a tool under `_meta`
  (`{"raxor.sources": {...}}` on tool_call/tool_call_update).
  Server-validated (≤32 sources, ≤32KiB, title required, http(s)
  URLs only, duplicate ids rejected); valid parts persist as data
  parts and render as a Sources list with inline `[n]` citation
  chips (1-based position); unknown/malformed parts degrade to
  state-only (`/acp/lastUpdate`) and never render. RAXOR does not
  fabricate citations — no sources part, no chips.
- 2026-12-24 WAVES defaults accepted (LI): group 3 C2 built as
  proposed — frontend tools in `@raxor.ai/ui` via the
  `frontendTools` registration prop on `<RaxorChat/>`. Declared per
  run in AG-UI `tools` (server-validated names/schemas, malformed
  declaration = 400), catalogued to the agent in the ACP prompt;
  the agent calls one by emitting a tool_call with the declared
  name and ending its turn (ACP has no mid-prompt tool-result
  channel, so calls are turn-boundary: run finishes with
  `pendingToolCallIds`). Execution is client-side in the host
  handler; mutating tools require an approval-style confirm first
  (decline returns an error result, handler never runs); results
  are recorded as persisted tool-call parts and returned to the
  agent as a labelled prompt on the follow-up run. No
  client-originated shared-state writes: the result is the only
  channel back. An agent-claimed result for a frontend-owned call
  is ignored.
- 2026-12-25 real-agent correction (LI Copilot test) supersedes
  the C2 transport above: Copilot refused the prompt-text catalog
  as not callable. Frontend tools are now exposed as a real MCP
  server (`raxor-frontend`, `raxor-server frontend-mcp` stdio)
  passed in ACP `session/new|load|resume` `mcpServers`; calls
  proxy to raxor-server (per-session token env) and queue for the
  browser host, which executes (confirm gate unchanged) and posts
  the result mid-prompt. No text catalog, no turn-boundary
  follow-up, agent tool_call updates settle normally (part still
  marked `frontend:true`). Remote agents get no MCP server.
  Also: Effort pill always renders (fallback "not exposed by
  agent"); Mermaid fences render (lazy, strict) and GFM tables
  render (remark-gfm + single-line table normalization) because
  real agents emit Markdown, not data parts.
- 2026-12-24 WAVES defaults accepted (LI): group 3 C3 built as
  proposed — generative UI is a static allowlist only.
  `raxor.generative` v1 data part with exactly three kinds
  (`table` ≤12 cols/≤100 rows, `spec-sheet` ≤64 entries,
  `bar-chart` ≤64 points), producer-sent like B8 (agent
  `raxor_data_part` update or tool `_meta`), server-validated and
  size-capped (≤32KiB part, scalar cells only, unknown fields
  stripped). No arbitrary component names and no HTML from the
  agent — strings render as text. Unknown kind/oversize/invalid
  degrades to state-only and never renders.
- 2026-12-24 WAVES defaults accepted (LI): group 4 built as proposed —
  C1 message edit forks a branch (parent/branch ids on messages+runs,
  original retained, per-branch ACP session: resume/load reattach when
  the agent advertises it, else a new session seeded with labelled
  ancestor-only branch history) and D5 subagent substitution
  transitions with fusion-place context in the tool-level Petri
  projection (observability only; context read readonly, result
  returns as provenance, no version bump; `web`/`external` source
  places stay distinct and tool-level only).
- 2026-12-24 WAVES defaults accepted (LI) — C4 CLOSED,
  decided-not-building: RAXOR generates no follow-up suggestions.
  Suggestions come only from the agent (`prompt_suggestions_update`
  -> recommendation/suggestion cards, dismissible, never auto-sent);
  the static empty-state starter chips are not generated follow-ups
  and remain. Revisit only if agents do not emit suggestions or LI
  reverses. No generator code exists or is to be added under this
  decision.
- 2026-12-24 WAVES defaults accepted (LI) — C7 CLOSED,
  decided-not-building: duplex voice conversation is out for v1
  (browser STT/TTS quality/latency, no ACP voice channel). Dictation
  (browser speech recognition, audio never reaches raxor-server) and
  read-aloud (browser speech synthesis) remain separate manual
  controls; there is no listen->speak->listen loop and no
  server-side ASR/TTS.
- 2026-12-24 WAVES defaults accepted (LI) — E6 CLOSED, deferred:
  the hosted stateless world (hosted handlers + external durable
  queue) is not built until a hosted deployment is actually wanted;
  the local in-process world is the product. The deterministic
  handler in `raxor-workflow` (refuses semantic transitions) is
  unwired library code, not a hosted deployment: no external queue,
  no hosted execution.
- 2026-12-24 WAVES defaults accepted (LI) — E7 CLOSED, permanent:
  Petri/workflow is projection-only permanently — formal conceptual
  mapping for visualisation/observability only, no authored nets,
  no firing transitions from the UI, no full execution semantics,
  no engine bloat. The schema/reducer in `raxor-workflow` exist and
  are tested but do not drive run execution; the agent/worker
  executes, the net visualises. Revisit only on explicit LI
  reversal.
- 2026-12-24 release preparation (no publish): npm publish order is
  `@raxor.ai/react` -> `@raxor.ai/ui` -> `@raxor.ai/cli` and must go
  through `pnpm publish` (it rewrites `@raxor.ai/ui`'s
  `workspace:*` dependency on `@raxor.ai/react` to the release
  version; plain `npm publish` would ship `workspace:*` verbatim).
  First publish of each npm package and crate is manual with LI's
  own auth (trusted publishing can only be configured once the
  package/crate exists), then OIDC via the tag workflows; see
  docs/RELEASE-SETUP.md. `raxor-server`'s internal dependencies now
  carry `version = "0.1.0"` alongside `path` so `cargo package`
  accepts the manifest.
