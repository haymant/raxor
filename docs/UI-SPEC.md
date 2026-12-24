# @raxor.ai/react — headless UI spec (CopilotKit patterns, no CopilotKit dependency)

Date: 2026-12-24 (Asia/Singapore)
Decision (LI, 2026-12-24): **Option C.** Build `@raxor.ai/react` headless on
`@ag-ui/client`, following CopilotKit's UI patterns, **without** using
CopilotKit itself. No `@copilotkit/*` packages, no Copilot Runtime sidecar,
no `selfManagedAgents` licensing question, and assistant-ui (ADR §14) is
dropped — one chat stack, ours.

## Why this is viable

`@ag-ui/client` already provides the transport/runtime substrate CopilotKit
itself builds on: `AbstractAgent` (state, message history, event processing),
`HttpAgent` (POST `RunAgentInput`, SSE event stream, `headers`, `abortRun()`),
`AgentSubscriber` per-event handlers, middleware, and RxJS event streams.
`@ag-ui/core` provides the event/message/tool types. AG-UI 1.0 defines the
event families we render (lifecycle, text, tool calls, state snapshot/delta,
activity, reasoning, interrupts with `resume`). Everything CopilotKit adds
above that — surfaces, slots, hooks, registries — is pattern, not protocol,
and is what `@raxor.ai/react` reimplements under its own names.

Dependencies: `@ag-ui/client` + `@ag-ui/core` (exact-pinned at scaffold time,
re-verified then; this train moves fast), React 19 peer. No zod requirement:
frontend-tool parameters are JSON Schema, with an optional validator hook so
host apps may bring zod themselves.

## Layering

```text
@raxor.ai/react
  transport/   RaxorHttpAgent extends HttpAgent
  store/       event reducer + external store (useSyncExternalStore)
  hooks/       useRaxorAgent, useFrontendTool, useRenderTool, ...
  components/  headless primitives + default styled surfaces, slots
  theme/       CSS variables (--rx-*), prefixed classes, no global resets
```

### 1. Transport — `RaxorHttpAgent`

- `new RaxorHttpAgent({ url, getAccessToken, conversationId, ... })` →
  `HttpAgent` with `Authorization: Bearer …` injected per request (async token
  provider so Tauri bridge / refresh flows work; token never bundled).
- Injects RAXOR correlation into `forwardedProps`
  (`conversationId`, `acpSessionId`, `profileId`, `profileRevision`,
  `workspaceId`, `eventCursor`) per ADR §5.
- Cancel: `abortRun()` locally **plus** `POST /api/v1/runs/{runId}/cancel`
  (durable cancellation is server-side; aborting the fetch alone must not be
  the semantics).
- Reconnect/replay (RAXOR extension, since AG-UI SSE has no
  `Last-Event-ID` resumption): on stream drop mid-run, re-POST same `runId`
  with `eventCursor` in `forwardedProps` = attach/replay only, never a new
  prompt. Cursor gap → server sends snapshot then live events. New prompt =
  new `runId`, always.
- Message-history trimming middleware: server stores history, so default to
  sending only new messages + resume entries (configurable), instead of
  resending the whole transcript every run.

### 2. Store — one reducer over AG-UI events

State slices: `messages` (stitched by message ID from
TEXT_MESSAGE_START/CONTENT/END/CHUNK, reasoning likewise), `toolCalls`
(TOOL_CALL_START/ARGS/END/RESULT stitched by toolCallId, args accumulated as
streamed JSON), `sharedState` (STATE_SNAPSHOT replace, STATE_DELTA RFC 6902
JSON Patch), `activities` (ACTIVITY_SNAPSHOT/DELTA), `interrupts` (open
approval/input gates), `runStatus` (idle/running/waiting_approval/error),
`suggestions`. Selector-based subscriptions with token-batching so a streaming
message re-renders only its bubble, not the workspace panels.

### 3. Hooks (CopilotKit pattern → RAXOR name)

| Pattern | `@raxor.ai/react` | Notes |
|---|---|---|
| Provider | `<RaxorProvider agent={…} \| url getAccessToken>` | one agent registry, keyed by agentId |
| `useAgent` | `useRaxorAgent({ agentId, updates })` | messages, state, isRunning, run/stop |
| `useFrontendTool` | `useRaxorFrontendTool({ name, description, parameters, handler, render })` | sent in `RunAgentInput.tools`; handler runs in browser; result returned as tool message on next run |
| `useRenderTool` / default | `useRaxorRenderTool(name, renderer)`, `useRaxorDefaultRenderTool(renderer)` | render-only, for server/ACP tool calls: diff card, shell card, file card |
| `useComponent` | `useRaxorComponent({ name, parameters, render })` | static generative UI: registered components only |
| `useHumanInTheLoop` | `useRaxorHumanInTheLoop({ name, parameters, render })` | model-initiated question/approval tool |
| `useInterrupt` | `useRaxorInterrupt(renderer)` | server checkpoint interrupt = RAXOR approval gate (below) |
| `useAgentContext` | `useRaxorContext(description, value)` | → `RunAgentInput.context` |
| suggestions | `useRaxorSuggestions({ instructions \| static })` | suggestion pills above composer |
| threads | `useRaxorThreads()` | REST-backed (`/api/v1/conversations`), archive/restore; no Intelligence |
| programmatic | `useRaxor().runAgent() / .stopAgent()` | drive runs from app code |

### 4. Approvals — interrupt/resume over durable gates

AG-UI 1.0 approval shape: run ends with an `interrupt` outcome; client starts
a new run on the same `threadId` with a `resume` array answering every open
interrupt. RAXOR keeps its server-enforced semantics behind that shape:

1. Server persists the approval record **before** emitting the interrupt
   (ADR §9 unchanged), interrupt payload carries `approvalId`, capability,
   target, workspace, risk summary, expiry, policy revision.
2. UI renders the approval card (Allow Once / Always Allow / Deny) from the
   interrupt; the card is a view, not the gate.
3. Click → `POST /api/v1/approvals/{id}/decision` first (idempotent,
   authoritative, works from another client too), then `runAgent` with
   `resume: [{ interruptId, status, payload: { approvalId, decision } }]`.
   Server validates the resume against the durable record; a resume that
   disagrees with the recorded decision is rejected.
4. If the resume run is lost (disconnect), reconnect snapshot re-surfaces the
   decided-but-not-resumed approval so the UI can re-send resume. Deny and
   expiry follow the transition's denial path server-side.
5. Always Allow creates the session-scoped `capability_grants` row
   server-side; the UI never asserts grants.

### 5. Surfaces and slots

- `<RaxorChat>` inline pane (base primitive), `<RaxorSidebar>` collapsible
  docked, `<RaxorPopup>` floating — same slots as the pattern:
  `messageView`, `input`, `scrollView`, `suggestionView`, `welcomeScreen`,
  plus RAXOR slots `approvalView`, `toolCallView`.
- Headless primitives (`<RaxorMessages>`, `<RaxorComposer>`, …) for hosts
  building their own layout; styled defaults use `--rx-*` CSS variables and
  `rx-` prefixed classes, no global resets, so embedding in fina-builder or
  other hosts does not leak styles. Optional shadow-DOM wrapper deferred
  (portal/focus complications) unless a host requires it.
- Workspace layout (in `raxor-ui`, composed from the package): threads rail ·
  chat centre · right panel (Petri workflow projection / plan, artifacts,
  approvals queue). Large artifacts by lake reference, never inline in
  shared state.
- Composer chrome (RAXOR, above the input slot): workspace/worktree,
  profile, agent/model selectors; attachment upload to artifact API.
- Markdown rendering sanitized; code/diff rendering lazy-loaded; reasoning
  collapsible; tool cards show status (running/awaiting approval/done/failed).

### 6. Generative UI scope

First release: **static** registered components only (`useRaxorComponent`,
render-tool registry) — developer-reviewed components with typed props.
Declarative/open-ended generative UI (A2UI, MCP Apps, model-composed layout)
is explicitly deferred: it needs an allowlist/validation/sandbox design and
must not ride in on the chat package by default.

### 7. Package shape

```text
packages/raxor-react/        # publishes as @raxor.ai/react
  src/transport/ store/ hooks/ components/ theme/
  exports: "."  "./headless"  "./styles.css"
  peerDependencies: react ^19, react-dom ^19
  dependencies: @ag-ui/client, @ag-ui/core (exact pins)
```

`apps/raxor-ui` consumes it for the full workspace; `@raxor.ai/cli` CLI and
Tauri shell wrap the same app. No server code in the package; transport is
plain HTTPS/SSE to `raxor-server`, so web, Tauri, and embedded hosts share
one path.

### 8. Testing

- Reducer unit tests per event family (stitching, JSON Patch, interrupt
  open/close, snapshot-after-gap).
- Fake AG-UI server fixture (deterministic SSE scripts: text stream, tool
  call + diff, approval interrupt → resume, state delta, run error,
  disconnect/replay) — shared with server-side bridge tests.
- Playwright E2E against fake server + `raxor-ui`; live Copilot ACP test
  stays server-side gated.
- Accessibility: composer/labels/focus trap in popup/sidebar, reduced-motion,
  keyboard approve/deny with confirmation for Always Allow.

## ADR amendments implied by this decision

- §14: replace "assistant-ui integration" with "`@raxor.ai/react` headless on
  `@ag-ui/client`, following CopilotKit surface/slot/hook patterns; no
  CopilotKit or assistant-ui dependency."
- §5: approval continuation = AG-UI interrupt + `resume` run, validated
  against the durable approval record (REST decision authoritative).
- §18 acceptance: UI rendering tests run against the fake AG-UI fixture;
  no Copilot Runtime in any deployment topology.
