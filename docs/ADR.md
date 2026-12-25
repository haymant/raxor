# RAXOR Architecture Decision Record and Muse Agent Handoff

**Status:** Accepted implementation baseline — see Revision 2026-12-24 below for implemented reality; superseded passages are marked inline, original text retained  
**Repository:** `https://github.com/haymant/raxor` ~~(empty baseline; Muse is authorized to push directly)~~ **SUPERSEDED:** repo is populated and pushed (local main `00675f1` at revision time); push route/authorization per `docs/DECISIONS.md` and `docs/RELEASE-SETUP.md`  
**Audience:** Muse implementation agent and maintainers  
**Date:** 2026-12-24  
**Scope:** First releasable RAXOR monorepo, server, UI packages, workflows, and macOS-first desktop target

## Revision 2026-12-24 (implemented reality)

This ADR was written as a pre-implementation handoff. The system was then
built the same day (Waves 0–5 plus assistant-ui/Petri/shell passes; commits
`ceb9545`..`00675f1`). Where implementation or a later LI decision diverged
from the text below, the passage is marked **SUPERSEDED** inline with a
pointer here; history is not silently rewritten. Authoritative companions:
`docs/DECISIONS.md` (dated decisions), `docs/PROGRESS.md` (wave counts —
note: its final-verification counts predate later passes),
`docs/ASSISTANT-UI-ADR-MAP.md` (34 components), `docs/ASSISTANT-UI-ELEMENTS.md`
(151 elements; Agents 57–65 implemented), `docs/WORKFLOW-PETRI-MAP.md`
(Petri projection), `docs/WAVES.md` (not-yet-implemented inventory).

### What actually shipped, where it differs from this ADR

| Area | ADR said | Implemented reality |
|---|---|---|
| npm scope / packages (§1, §3, §14–§16) | `@raxtor/react`, `@raxtor/ui` CLI in `packages/raxor-ui-cli/` | LI reserved org **`raxor.ai`**: `@raxor.ai/react` (headless), `@raxor.ai/ui` (component library, `packages/raxor-ui`), and — **LI decision 2026-12-24 resolving the A2 name collision** — `@raxor.ai/cli` (CLI, `packages/raxor-ui-cli`, bin `raxor-cli`, `npx @raxor.ai/cli`). Publish workflow publishes all three; first publish still needs LI npm auth. |
| UI architecture (§14) | Single app shell; `@raxtor/react` exposes provider **and components**; assistant-ui "integration" unspecified | **Option C (LI):** `@raxor.ai/react` is headless on `@ag-ui/client`/`@ag-ui/core` 1.0.7, CopilotKit patterns/conventions, **no `@copilotkit/*`, no Copilot Runtime**. All assistant-ui/xyflow/lucide deps live in the publishable library **`packages/raxor-ui` (`@raxor.ai/ui`)** exporting `<RaxorChat agentId className serverUrl apiKey theme/>` + `styles.css` + composable panels/elements. Web app `apps/raxor-ui` is a ~20-line thin shell (env/`?theme=` + mount); Tauri `apps/raxor-desktop` wraps the same web dist. No Tailwind/shadcn; `--rx-*` CSS variables. |
| Shell (§14) | (implicit sidebar app) | **Dialog shell (LI):** no sidebar, chat full-width always; tiny 36px header, title truncation, overflow menu; each panel (ACP service, conversations, workspace, agent, capability grants, runs, workflow, artifacts, session activity) is an independent popup card dialog from a header icon — draggable, corner-resizable, multi-open with z-order, geometry persisted per dialog (localStorage), viewport-clamped. `defaultOpenDialogs` (default `["connection"]`, auto-closes on connect). |
| ACP surface (§4) | lifecycle list; fs/terminal implied | Pinned `agent-client-protocol =5.10.0` (schema 1.26.1), ACP v1; v2 behind `RAXOR_ACP_V2=1` preview opt-in, not enabled as a wire (E9, 2026-12-24: flag recorded in the negotiation record, v1 offered/accepted only, v2 answer rejected rather than speaking v1 methods over a v2 negotiation; SDK `unstable_protocol_v2` schema compile-checked behind raxor-protocol `acp-v2-preview` cargo feature, default off/unwired). Capability-gated `session/resume` > `session/load` > `session/new` restart-continue implemented (durable `acp_session_id`, fallback on agent error recorded in `acp.negotiation`). Client advertises **no fs/terminal** capabilities; advertises `plan`, `subagents`, `session.notices`, `session.compaction`, `session.configOptions`, `elicitation: {form:{}}`. `session/update` is formally mapped variant-by-variant to assistant-ui elements (ELEMENTS.md table): text/reasoning/tool/plan/subagent/usage/commands/mode/config/notice/compaction fold into per-session state seeded into each run's `STATE_SNAPSHOT`; never emitted as CUSTOM spam. Live Copilot CLI stdio verified on LI's Mac; remote ws/http implemented behind the same interface, live tunnel unverified. |
| Elicitation (§4/§5/§9 — absent) | not mentioned | **Implemented as a durable gate exactly like approvals:** ACP `elicitation/create` (form mode; option-list + question-flow elements 62/63), row in `elicitations` (migration 0005) persisted before the AG-UI interrupt, `POST /api/v1/elicitations/{id}/answer` authoritative, resume validated against it, agent answered in the same prompt (no rerun). URL mode shows link + confirm. Real-agent emission live-unverified; fake agent drives CI. |
| Approvals (§9) | Allow Once / Always Allow / Deny, durable | As specified, plus: permission **option selection by kind** (not index), **approval auto-resume** of the same prompt (single user message), approval notes, auto-grant shield notes in timeline, grants panel with revoke. REST decision authoritative; AG-UI interrupt+resume validated against it. |
| Workspace (§7/§8) | one absolute root per conversation, optional worktree | **Reusable registered workspaces** (host-scoped canonical root, `UNIQUE(host_id, root_path)`, `execution_hosts`); per-conversation worktree under `RAXOR_LAKE_DIR/worktrees/<workspace_id>/<worktree_id>`; runs/approvals snapshot workspace+worktree; `capability_grants` extended (no `workspace_grants`). **Workspace binding supersedes ACP session cwd** (relative-cwd bug fixed); permission targets outside the bound root go through HITL. |
| Persistence (§5/§7) | conversations/sessions/runs/events | Plus: ordered message **parts** persisted (`messages.parts_json`, migration 0003 — reasoning/tool/approval parts restore on reload; reasoning retention decided by LI expectation), **folded session state** (`acp_sessions.state_json`; `session_info_update` title/usage/commands/mode/plan survive reload/restart), **session activity log** with monotonic session state, feedback rows, draft restore. Postgres keeps TEXT/INTEGER logical types identical to SQLite (one sqlx Any-pool path; no JSONB/TIMESTAMPTZ). |
| Reconnect (§5/§13) | client reconnects with run ID + cursor, replay/snapshot | Server side as specified (persisted events, per-run sequence, SSE id = cursor, same `runId`+`eventCursor` = attach/replay only). **UI resumable-stream reattach is wired** (Wave A1, 2026-12-24: transport persists runId+cursor, reload mid-run reattaches with exactly-once replay). |
| Petri / workflow (§10–§12) | canonical schema; reducer/projection/deterministic execution first release; hosted stateless world | Schema + `crates/raxor-workflow` reducer (joins/fan-out/effects/leases/fencing/retry/cancel) exist and are tested, but per **LI constraint the shipped Petri layer is observability-only projection**: it must not bloat the execution engine; the agent/worker executes, the net visualises. Formal conceptual mapping (CPN context model: tokens carry context colour; tool classes; HITL-as-guard; source places with readonly edges; worktree token whose commits are versions) in WORKFLOW-PETRI-MAP.md. xyflow diagram: places = circles with token dots, transitions = rectangles, concise diagram as index + element-populated detail, draggable nodes with persisted layout + reset. No authored nets, no firing transitions from UI, no hosted stateless execution of semantic nodes (deterministic handler refuses semantic). |
| Config (§6/§8) | `DATABASE_URL`/`RAXOR_LAKE_DIR` required | Default to `./.raxor-lake` for local first-run ergonomics; env overrides; hosted must set explicitly. Auth always on incl. local bootstrap (0600 key file in lake) as specified. CORS tightened (Wave A4, 2026-12-24): `RAXOR_SERVER_PUBLIC_ORIGIN` exact-origin allowlist, loopback-only by default, never `Any`. |
| Tests (§18) | CI must prove … | Counts at the original revision: cargo 35 runnable tests, Playwright 19 browser tests (both since grown — final WAVES gate counts in `docs/WAVES.md` header, 2026-12-24); vitest in react/cli/ui packages, deterministic fake ACP agent in CI, Postgres via CI service container. Live Copilot verified manually on LI's Mac; live tunnel, macOS signing, registry publishing remain external (`docs/RELEASE-SETUP.md`). |

The §3 proposals inventoried in `docs/WAVES.md` were all decided by LI
on 2026-12-24 (all WAVES defaults accepted): Waves A/B/D and the
buildable C/E items are implemented; four items are closed
decided-not-building (below); only the five external items E1–E5
(npm/crates.io first publish, Tauri signing, live tunnel verification,
Vercel) remain, each gated on LI auth/Mac/accounts — see
`docs/WAVES.md` header and `docs/RELEASE-SETUP.md`.

### Closed decided-not-building (LI, 2026-12-24, all WAVES defaults accepted)

- **C4 Generated follow-up suggestions — not built.** RAXOR generates
  no follow-ups; suggestions come only from the agent
  (`prompt_suggestions_update` → recommendation/suggestion cards,
  dismissible, never auto-sent). Static empty-state starter chips are
  not generated follow-ups and remain. Revisit only if agents do not
  emit suggestions or LI reverses.
- **C7 Duplex voice conversation — out for v1.** Browser dictation
  (speech recognition; audio never reaches `raxor-server`) and
  read-aloud (speech synthesis) remain separate manual controls.
  No listen→speak→listen loop, no ACP voice channel, no server-side
  ASR/TTS (browser STT/TTS quality/latency).
- **E6 Hosted stateless world — deferred.** No hosted handlers +
  external durable queue until a hosted deployment is actually
  wanted; the local in-process world is the product. The
  deterministic handler in `raxor-workflow` (refuses semantic
  transitions) is unwired library code, not a hosted deployment.
- **E7 Workflow authoring / Petri engine — projection-only
  permanently.** Formal conceptual mapping for
  visualisation/observability only: no authored nets, no firing
  transitions from the UI, no full execution semantics, no engine
  bloat. The `raxor-workflow` schema/reducer exist and are tested
  but do not drive run execution. Revisit only on explicit LI
  reversal. **[REVERSED — LI, 2026-12-25: `docs/WORKFLOW-ADR.md`
  accepted; deterministic executable workflows (Slice 1) ship
  behind `RAXOR_WORKFLOWS` (opt-in at acceptance; on by default since Wave R6, `=0` disables), separate from the ACP-run
  projection, which remains observability-only.]**


## 1. Executive decision

RAXOR is a protocol-driven, thin-client agent workspace. `raxor-server` is the authoritative application backend and ACP client. It connects to coding agents using ACP v1 as the production baseline (with optional v2 Preview support gated behind `initialize` version negotiation and feature flags), pinned to an exact revision and official generated types. It translates ACP events and lifecycle into AG-UI events for browser and Tauri clients.

The UI does not implement ACP and does not own execution state. `raxor-ui` and `@raxtor/react` **[SUPERSEDED names/architecture: `@raxor.ai/react` headless + `@raxor.ai/ui` library `<RaxorChat/>`; see Revision]** consume the AG-UI `/ag-ui` stream and versioned REST side channels. `raxor-server` owns conversations, ACP sessions, runs, profiles, approvals, artifacts, workflow projections, authentication, persistence, reconnect, and policy enforcement.

The workflow model is canonical Petri-net data from day one, primarily for observability and high-level planning. Full editable graph authoring and complete Petri execution semantics may be staged, but places, transitions, tokens, provenance, fan-out, merge, join, retry, failure, and cancellation cannot be postponed or replaced with an opaque custom DAG. **[SUPERSEDED in scope by LI constraint: shipped Petri is observability-only projection over the run/tool history; schema+reducer exist, execution stays with agent/worker — see Revision and WORKFLOW-PETRI-MAP.md.]**

Local/Tauri execution uses an in-process Rust/Tokio/Axum world with SQLx (SQLite + Postgres) and a persistent headless server/worker. Hosted execution would use Postgres plus an external durable queue and stateless transition handlers — **deferred (E6, LI 2026-12-24): not built until a hosted deployment is actually wanted; the local in-process world is the product.** Vercel may host the static SPA only; it must not host persistent ACP subprocesses, WebSocket daemons, or schedulers.

## 2. Reviewed inputs and non-negotiable corrections

This ADR reconciles the original `raxor-ui-handoff-spec.md`, Copilot review, the secondary architecture discussion, ACP/AG-UI references, RIGA repository conventions, and confirmed user decisions.

The secondary discussion is useful for durable workflow design but contains terminology and boundary errors. ACP means **Agent Client Protocol**, not “Agent Communication Protocol,” and is authoritative for the server-to-coding-agent connection. AG-UI is the browser/Tauri-facing stream from `raxor-server`. MCP is for agent-to-tool/workflow-tool operations, not UI transport. A future A2A gateway is deferred and must use the same run, token, provenance, approval, and effect identities.

## 3. System boundaries

```text
Browser / Tauri React UI / future TUI
        │ AG-UI POST + SSE; REST /api/v1; local Tauri bridge where applicable
        ▼
raxor-server
  auth • CRUD • policy • persistence • workflow projection/kernel • ACP↔AG-UI bridge
        │ ACP v1 (v2 gated) over stdio (Tauri/local) or Streamable HTTP / WebSocket (remote/web)
        ▼
Coding agent service (Copilot CLI or compatible ACP agent)
```

`raxor-ui` is a thin React application shell. `@raxtor/react` is an embeddable runtime and component package. `@raxtor/ui` is the CLI/package entry point (`npx @raxtor/ui`), located in `packages/raxor-ui-cli/` with `package.json` `"name": "@raxtor/ui"`. **[SUPERSEDED: scope is `@raxor.ai`; `@raxor.ai/react` is headless-only (Option C, no components, no CopilotKit); components live in `packages/raxor-ui` exporting `<RaxorChat/>`; `apps/raxor-ui` is a ~20-line shell and Tauri wraps its dist. CLI renamed to `@raxor.ai/cli` (bin `raxor-cli`) by LI decision 2026-12-24; library keeps `@raxor.ai/ui`. See Revision.]** `raxor-server` is the only component that speaks ACP in the first release. The server may expose MCP tooling to an agent, but that does not change the UI transport.

## 4. ACP decision & transport recommendation

ACP v1 is the authoritative production protocol. ACP v2 (Preview) may be supported only behind version negotiation at `initialize` and an explicit feature flag (treating v2’s removal of client-side `fs`/`terminal` capabilities as an additive negotiation concern rather than breaking v1). At implementation time Muse must determine the latest stable ACP v1 SDK/schema revision, pin the exact crate/package revision, record it in the repository, and use official schemas/generated types rather than inventing a custom protocol. If no published ACP v1 crate/schema is resolvable in the target environment, Muse must document the blocker and vendor a pinned schema fixture rather than silently inventing wire types.

**Recommended transports by target:**
- **Tauri / local desktop (`stdio` required):** Local agents run as subprocesses communicating via newline-delimited JSON-RPC 2.0 over `stdio`. This is mandatory for local Tauri desktop execution.
- **Web / remote ACP (ACP transport RFD recommendation):** Per the ACP Streamable HTTP & WebSocket Transport RFD, clients supporting remote ACP over HTTP should support **both Streamable HTTP (HTTP/2 + `Acp-Connection-Id` / `Acp-Session-Id` headers, `200 OK` on `initialize`, `202 Accepted` on session POSTs, connection- and session-scoped `GET` SSE streams) and WebSocket upgrade (`GET` with `Upgrade: websocket`, text frames, cookie/session affinity)** so servers can deploy WebSocket-only for low-latency bidirectional streaming or Streamable HTTP where WebSocket is constrained. Implement WebSocket as the primary remote transport and Streamable HTTP as the companion HTTP profile under one server-side ACP client interface.

The implementation must cover the ACP lifecycle needed by the product:

- `initialize` with capability negotiation (and v1/v2 gating);
- `session/new`, and capability-gated `session/load` or `session/resume`;
- `session/prompt` and ACP update notifications;
- `session/request_permission` mapped to durable RAXOR approval gates;
- **[ADDED in implementation, absent from original ADR]** `elicitation/create` mapped to a durable elicitation gate (persist before interrupt, REST answer authoritative, resume validated, same prompt continues); client advertises no fs/terminal capabilities, but does advertise plan/subagents/notices/compaction/configOptions/elicitation-form (see Revision);
- `session/cancel` with durable cancellation state;
- JSON-RPC 2.0 correlation, errors (including rejecting JSON-RPC batch arrays with `-32600`), and request timeouts.

Local stdio ACP may operate without network authentication. Remote ACP must authenticate. The expected test service resembles:

```text
wss://kx1vb4xv-3333.use.devtunnels.ms
X-Tunnel-Authorization: tunnel <ACP_TUNNEL_TOKEN>
```

The successful `acp-ui.github.io` connection proves basic reachability and tunnel authentication only; it does not prove complete RAXOR ACP compatibility. Muse must provide a deterministic fake ACP agent for CI and a separately gated live Dev Tunnel test.

The ACP client must support `stdio`, `remote-ws`, and `remote-http` through one server-side interface. Remote tunnel headers and tokens must be server-side environment configuration, never browser-bundled secrets or persisted in per-profile DB rows.

## 5. AG-UI and HTTP contracts

`raxor-server` implements the ACP-to-AG-UI bridge. The canonical agent endpoint is:

```text
POST /ag-ui
Content-Type: application/json
Accept: text/event-stream
```

`POST /ag-ui` is the run-start and stream entry point: it MUST be idempotent on `runId`, creating/attaching the `Run` record if not pre-created (and supporting `resume` payloads for interrupt/approval continuations). The request body is the AG-UI `RunAgentInput` shape, including the RAXOR conversation/session/run correlation fields through supported standard/custom fields. The response is an SSE stream using `id: <eventId>` and `event: <ag-ui-type>` framing with standard AG-UI lifecycle, text-message, tool-call, state snapshot/delta, and custom/raw events. Translation must preserve ACP request IDs, RAXOR event IDs, run IDs, and ordering metadata.

Versioned REST side channels live under `/api/v1`, with an OpenAPI document generated or checked into the repository. REST covers health/readiness, API keys, conversations, sessions, runs, profiles, workflows, approvals, artifacts, workspace metadata, and event snapshot/replay. REST is not a replacement for AG-UI streaming.

The server must retain a run after a client disconnects. A client reconnects with run ID and event cursor (opaque cursor encoding `(sequence, epoch/revision)`). If the cursor is valid, the server replays retained events and continues the stream. If it is missing, invalid, or outside the retention window, the server sends a current workflow/run snapshot and then live events. Event IDs are unique; per-run sequence numbers are monotonic. **[PARTIALLY SUPERSEDED / OPEN: server replay shipped (same runId+eventCursor = attach/replay only); wiring reattach into the assistant-ui runtime path in `@raxor.ai/ui` is not yet done — `docs/WAVES.md` Wave A.]**

### Concrete handoff schemas

These schemas are normative starting contracts for Muse. They may be represented as Rust structs plus generated TypeScript/OpenAPI types, but field meaning and identity relationships must remain compatible. The ACP wire types themselves must come from the pinned official ACP schema and are not redefined here.

```ts
type Id = string

interface RaxorRunAgentInput {
  threadId: Id                 // AG-UI conversation/thread identity
  runId: Id
  messages: unknown[]          // official AG-UI message shape
  state?: unknown
  tools?: unknown[]
  resume?: unknown
  forwardedProps?: {
    conversationId: Id
    acpSessionId?: Id
    profileId?: Id
    profileRevision?: number
    workspaceId?: Id
    eventCursor?: string
  }
}

interface RaxorEventEnvelope<T = unknown> {
  protocolVersion: "raxor.v1"
  eventId: Id
  conversationId: Id
  runId: Id
  acpSessionId?: Id
  workflowId?: Id
  sequence: number
  timestamp: string       // RFC 3339 UTC
  kind: string
  payload: T
  source: "acp" | "workflow" | "approval" | "artifact" | "server"
}

interface Conversation {
  id: Id
  title?: string
  activeSessionId?: Id
  workspaceId?: Id
  status: "active" | "archived"
  createdAt: string
  updatedAt: string
  archivedAt?: string
}

interface AcpSessionRecord {
  id: Id
  conversationId: Id
  agentId: Id
  transport: "stdio" | "remote-ws" | "remote-http"
  protocolRevision: string
  status: "new" | "active" | "closed" | "failed" | "archived"
  remoteEndpoint?: string
  createdAt: string
  closedAt?: string
}

interface Run {
  id: Id
  conversationId: Id
  acpSessionId: Id
  profileId: Id
  profileRevision: number
  workflowId?: Id
  status: "queued" | "running" | "waiting_approval" | "completed" | "failed" | "cancel_requested" | "cancelled"
  eventSequence: number
  createdAt: string
  startedAt?: string
  completedAt?: string
}

interface ScenarioProfile {
  id: Id
  revision: number
  name: string
  description?: string
  agentId: Id
  modelId?: string
  instructions?: string
  enabledTools: string[]
  workflowTemplateId?: Id
  approvalPolicyId: Id
  layout: "chat" | "split" | "workspace"
  createdAt: string
  updatedAt: string
}
```

The first OpenAPI contract must expose at least:

```text
GET    /api/v1/health
GET    /api/v1/conversations
POST   /api/v1/conversations
GET    /api/v1/conversations/{conversationId}
PATCH  /api/v1/conversations/{conversationId}
POST   /api/v1/conversations/{conversationId}/archive
POST   /api/v1/conversations/{conversationId}/restore
GET    /api/v1/conversations/{conversationId}/sessions
POST   /api/v1/conversations/{conversationId}/sessions
POST   /api/v1/conversations/{conversationId}/sessions/{sessionId}/archive
POST   /api/v1/conversations/{conversationId}/sessions/{sessionId}/restore
GET    /api/v1/runs/{runId}
POST   /api/v1/runs/{runId}/cancel
POST   /api/v1/runs/{runId}/archive
POST   /api/v1/runs/{runId}/restore
GET    /api/v1/runs/{runId}/events?after=<cursor>
GET    /api/v1/profiles
POST   /api/v1/profiles
GET    /api/v1/profiles/{profileId}/revisions
PATCH  /api/v1/profiles/{profileId}
GET    /api/v1/workflows/{workflowId}
GET    /api/v1/workflows/{workflowId}/snapshot
GET    /api/v1/approvals?status=pending
POST   /api/v1/approvals/{approvalId}/decision
GET    /api/v1/artifacts
POST   /api/v1/artifacts
GET    /api/v1/artifacts/{artifactId}
GET    /api/v1/artifacts/{artifactId}/download
PATCH  /api/v1/artifacts/{artifactId}
DELETE /api/v1/artifacts/{artifactId}
GET    /api/v1/api-keys
POST   /api/v1/api-keys
DELETE /api/v1/api-keys/{keyId}
```

The AG-UI endpoint accepts the official `RunAgentInput` plus the documented RAXOR correlation extension and emits standard AG-UI events. `RaxorEventEnvelope` is the persistence/replay envelope and may be carried in AG-UI custom/raw events; it is not a replacement for standard AG-UI event types.

## 6. Authentication and trust

**Auth is enabled by default for all deployments, including local/Tauri.** Clients (browser, Tauri UI, CLI) must send Bearer API-key authentication on all non-health endpoints and fail closed on missing, expired, revoked, or invalid tokens. Local dev and Tauri packaging may supply a documented default/bootstrap API key via configuration so out-of-the-box ergonomics remain smooth. Admin operations (create, list, revoke, rotate API keys) require `RAXOR_ADMIN_API_KEY` (checked via dedicated `X-Raxor-Admin-Key` header or scoped admin verification) and are never returned or stored in the browser.

Required configuration is deliberately small. `GITHUB_TOKEN` is a Muse/GitHub Actions automation credential for pushing the implementation and configuring repository workflows; it is not a required RAXOR server runtime secret.

```text
DATABASE_URL                 # default SQLite; required in all deployments
RAXOR_LAKE_DIR               # required artifact/conversation lake root
# [SUPERSEDED: both default to ./.raxor-lake locally for first-run ergonomics;
#  hosted deployments must still set them explicitly. See Revision.]
ACP_TUNNEL_TOKEN             # required only for authenticated remote ACP (env-only)
GITHUB_TOKEN                 # Muse/GitHub Actions only; not a RAXOR runtime secret
RAXOR_ADMIN_API_KEY          # required for API-key administration endpoints
RAXOR_API_KEYS               # JSON or CSV bootstrap list: {id,token_or_hash,scopes,expires_at}
RAXOR_SERVER_PUBLIC_ORIGIN   # optional origin/CORS configuration
```

Use secure hashes for stored API keys, key IDs for audit, constant-time verification, expiry/revocation, scope enforcement, and last-used timestamps. Enforce origin/CORS policy, request size limits, rate limits, and SSRF protections for any configurable remote endpoint. Never log tokens, authorization headers, or full prompt secrets.

The Dev Tunnel token is an ACP transport credential, not a RAXOR browser credential. Remote ACP authentication failure must be explicit and must not silently fall back to anonymous access.

## 7. Persistence and identity

`DATABASE_URL` is mandatory and defaults to a local SQLite URL for development/Tauri. PostgreSQL dialect support is mandatory for hosted/Vercel/Supabase deployment. Use SQLx migrations (or equivalent SQL-first migration runner) and run/test migrations against both SQLite and Postgres.

Required identities:

- **conversation:** user-visible thread; may contain multiple runs;
- **ACP session:** provider/agent execution context; profile or agent changes create a new ACP session by default;
- **run:** one execution attached to a conversation and ACP session;
- **profile:** versioned editable runtime configuration;
- **workflow:** canonical graph and execution revisions associated with a run;
- **artifact:** lake-backed file/blob/metadata object;
- **event:** immutable correlated update with event ID and sequence;
- **approval:** durable permission request and response;
- **capability grant:** durable, revocable, expiring session-scoped `Always Allow` record tied to policy revision;
- **effect:** idempotent external side-effect record;
- **workspace:** authorized absolute root and optional isolated worktree.

Conversation/session/run mappings must survive reconnect and server restart. CRUD includes archive and restore where appropriate. Deletion must use explicit semantics: archive first for conversations/sessions/runs; hard deletion, if supported, must be an admin operation with artifact/reference checks.

Profiles are editable and versioned in the first release. A profile captures provider/agent identity, model parameters, system/runtime behavior, tool policy, workspace policy, and metadata. Profile import/export may be deferred. Changing profile version for a new run must not mutate historical run behavior.

## 8. Workspace, artifacts, and lake

`RAXOR_LAKE_DIR` is mandatory **[SUPERSEDED: defaults to `./.raxor-lake` locally; see Revision]** and may point to local SSD, NAS, or another mounted durable filesystem. It stores conversation/run artifacts and attachment payloads through a stable layout, for example:

```text
<RAXOR_LAKE_DIR>/conversations/<conversation_id>/runs/<run_id>/artifacts/<artifact_id>/...
```

Artifact metadata is stored in the database; payloads use atomic writes, content hashes, size/type metadata, and path traversal protection. First release includes manual artifact CRUD, listing, download/stream, metadata update, and deletion with authorization checks. Automatic purge, backup, archival, deduplication policy, and lifecycle scheduling are deferred but must not invalidate the storage abstraction.

A conversation has one absolute workspace root by default. Additional directories require explicit authorization. Coding scenarios may use a dedicated Git worktree under the authorized root. **[SUPERSEDED model: reusable registered host-scoped workspaces + per-conversation worktree under the lake; workspace binding supersedes ACP session cwd; runs/approvals snapshot workspace+worktree. See Revision.]** Every file, Git, shell, and workspace operation must be checked against the assigned root/worktree; symlink escapes and arbitrary path traversal are rejected.

## 9. Approval model

Approvals are backend-enforced durable gates, not UI-only cards. Support:

- **Allow Once:** only the exact pending request;
- **Always Allow:** an exact session-scoped capability grant with narrow operation class/workspace, expiration, revocation, audit identity, and policy revision;
- **Deny:** records a denial and follows the transition’s configured denial/failure path.

The persisted request includes request ID, conversation/session/run/workflow/token/transition IDs, capability, target, workspace, risk summary, creation/expiry, and policy revision. Persist the request before emitting the UI event. Approval responses are idempotent and cannot be applied to another run, session, token, or revision. Reconnect replays unresolved approval gates.

Follow RIGA tool conventions: read-only tools may be allowed by profile policy; mutating/destructive tools such as write and shell require approval unless an exact session grant exists. Network access, arbitrary shell, and additional directories are separate capabilities. `Always Allow` must never mean “allow everything.”

## 10. Canonical workflow/Petri model

The schema is canonical from day one even if graph editing and full Petri execution are staged. At minimum include:

- `workflow_places`: stable place ID, workflow/revision, kind, label, metadata;
- `workflow_transitions`: stable transition ID, workflow/revision, kind, inputs, outputs, policy, metadata;
- `workflow_tokens`: token ID, place, parent token, state, payload reference, provenance, timestamps;
- `workflow_effects`: effect/idempotency key, intent/result, status, attempt, provider correlation, timestamps;
- `capability_grants`: session-scoped `Always Allow` grants with policy revision, expiry, and revocation;
- workflow revisions/snapshots, run mapping, event sequence, leases, and approval gates.

ACP tasks and updates project into the graph: a pending ACP prompt/request is a token in an input or waiting place; a started model/tool operation is an enabled transition; streamed progress is an event associated with the transition/token; completion moves a token to its output place; permission requests create an approval place/gate; errors move tokens to failure places; cancellation moves tokens to cancelled places. The projection must retain raw ACP correlation data.

Fan-out creates one child token per planned item with parent provenance and deterministic child key. Merge records each child result and preserves child identity. Join has an explicit policy: `all`, `any`, `quorum` (defaulting to `ceil(n / 2)` with explicit tie-break `fail` vs. `complete`), or `best_effort`, plus failure policy `fail_fast`, `wait_for_all`, or `continue_with_errors`. A join cannot fire until its policy is satisfied.

A hybrid plan is supported: a macro skeleton may be persisted up front while a running transition creates a versioned micro-subgraph for dynamic fan-out. Expansion is append-only for an execution revision. Graph edits create a new revision and never rewrite historical events.

The UI initially renders a read-only projection. Full editable workflow graphs and complete Petri execution semantics may be deferred, but schemas, reducer interfaces, projections, and deterministic tests are first-release requirements. **[SUPERSEDED scope (LI, E7 closed 2026-12-24): projection/observability only, permanently unless LI explicitly reverses — formal CPN mapping, tool classes, HITL-as-guard, source places with readonly edges, concise xyflow diagram + element detail, draggable persisted layout. The reducer exists and is tested but does not drive run execution. See Revision / WORKFLOW-PETRI-MAP.md.]**

### Migration-level schema baseline

Muse must create migrations for the following logical records. Exact SQL types may differ between SQLite and Postgres, but IDs are opaque strings/UUIDs, timestamps are UTC, JSON fields are validated at the application boundary, and unique constraints must preserve idempotency.

```sql
workflow_revisions(
  id, workflow_id, revision, run_id, status, graph_json,
  created_at, created_by,
  UNIQUE(workflow_id, revision)
)

workflow_places(
  id, workflow_revision_id, place_key, kind, label, metadata_json,
  UNIQUE(workflow_revision_id, place_key)
)

workflow_transitions(
  id, workflow_revision_id, transition_key, node_class,
  input_places_json, output_places_json, join_policy,
  failure_policy, retry_policy_json, resource_policy_json, metadata_json,
  UNIQUE(workflow_revision_id, transition_key)
)

workflow_tokens(
  id, workflow_revision_id, run_id, token_key, parent_token_id,
  place_id, state, branch_key, payload_ref, provenance_json,
  created_at, updated_at
)

workflow_events(
  event_id, run_id, workflow_id, sequence, previous_revision,
  revision, kind, payload_json, source, created_at,
  UNIQUE(run_id, sequence), UNIQUE(event_id)
)

workflow_effects(
  id, idempotency_key, run_id, token_id, transition_id,
  attempt, status, intent_json, result_json, provider_correlation_id,
  lease_owner, started_at, completed_at,
  UNIQUE(idempotency_key)
)

workflow_leases(
  id, token_id, transition_id, owner_id, status,
  lease_expires_at, heartbeat_at, attempt, retry_after,
  fencing_epoch
)

capability_grants(
  id, session_id, capability, target_pattern, workspace_id,
  policy_revision, expires_at, revoked_at, revoked_reason,
  created_at, created_by
)
```

The relational records are the durable source for snapshots and replay. `graph_json` is a versioned convenience representation, not a substitute for normalized places, transitions, and tokens. A transition execution must update token state, event sequence, effect ledger, and lease state transactionally wherever the selected database permits. Enforce at most one active lease per `(token_id, transition_id)` and require `fencing_epoch` validation on writes.

Approval and artifact records must include at least:

```sql
approvals(
  id, conversation_id, session_id, run_id, workflow_id,
  token_id, transition_id, tool_call_id, capability, target_json,
  workspace_id, status, scope, policy_revision, expires_at,
  created_at, decided_at, decided_by, revocation_reason
)

artifacts(
  id, conversation_id, session_id, run_id, workflow_id,
  storage_key, content_hash, mime_type, byte_size, metadata_json,
  retention_class, created_at, deleted_at
)
```

`approvals` must have an idempotent decision constraint or transaction path. `artifacts.storage_key` is never directly accepted from an untrusted client and must resolve beneath `RAXOR_LAKE_DIR`. These schemas are required even though automatic retention and full graph editing are deferred.

## 11. Workflow kernel and runtime modes

Create a dedicated Rust crate/module, initially `crates/raxor-workflow`. It owns the reducer, graph semantics, transition eligibility, token lifecycle, retry/cancellation policy, and execution-mode-neutral traits. It must not depend on React, AG-UI, or browser code.

Expose interfaces equivalent to:

```rust
trait WorkflowStore { /* snapshots, tokens, effects, leases, events */ }
trait WorkflowQueue { /* enqueue, claim, ack, retry */ }
trait WorkflowClock { /* deterministic tests */ }
trait WorkflowPolicy { /* approvals, retries, resources */ }
trait WorkflowExecutor { /* deterministic and semantic nodes */ }
```

**In-process world:** local/Tauri `raxor-server` uses Axum + SQLx (SQLite), a Tokio worker pool, in-memory channels/snapshots, durable checkpoints, and a headless process that survives UI detachment. This is the default local and future offline mode.

**Stateless hosted world:** hosted handlers use Postgres and an external durable queue. Each handler hydrates a token/transition, performs one idempotent step, records effect/result, updates the snapshot, and exits. The same reducer and policies apply in both worlds. **[CLOSED — DEFERRED (E6, LI 2026-12-24): not implemented as a deployment and not to be built until a hosted deployment is actually wanted. Only a deterministic handler exists in `raxor-workflow` (refuses semantic nodes, unwired); no external queue, no hosted execution. See `docs/WAVES.md` / `docs/DECISIONS.md`.]**

The workflow engine must not assume Vercel Functions provide persistent workers. A separate persistent service is required for live ACP and long-running local/remote daemon behavior.

## 12. Durable effects, leases, and recovery

Every external effect has an idempotency key based on workflow ID, token ID, transition ID, attempt, and execution epoch. Record an effect-intent before invoking a model/tool/provider and record normalized result, status, provider correlation, and timestamps afterward. Queue redelivery or local retry must return the prior result or a recoverable in-progress state rather than invoke the external effect twice.

Worker claims have owner ID, lease expiry, heartbeat, attempt count, retry-after, and monotonic `fencing_epoch`. Startup reconciliation reclaims expired leases and incomplete intents. Ambiguous external effects become `unknown` until an idempotent provider lookup or explicit operator decision resolves them; they must not silently become success.

Cancellation is durable. It prevents new transitions, requests provider/tool cancellation where supported, and leaves `cancel_requested` or a terminal cancelled state with an audit trail.

Scheduler policy includes priority lanes for interactive work, approvals, background work, and retry/reconciliation; per-workflow/conversation limits; worker/concurrency slots; bounded exponential retry with jitter; and maximum attempts. Deterministic validation, policy denial, unsupported capability, and other non-transient failures are non-retryable unless explicitly retried.

Before executing a transition, perform resource preflight for concurrency, memory, and declared GPU/VRAM requirements. Telemetry may be advisory when unavailable, but the policy interface and deterministic fake are required. Exact Apple MLX/VRAM integration is optional for the first release.

Classify nodes as deterministic (validation, mapping, joins, persistence, policy) or semantic (LLM generation, planning, extraction, classification). Deterministic nodes are replayable without model slots. Semantic nodes record provider/model/profile metadata and use the effect ledger.

## 13. Headless daemon and reconnect

The local server can run headless so a CLI/future TUI or Tauri UI can start a long workflow, detach, and reattach later. The database/lake is the source of truth. In-memory event buffering is an optimization only. A bounded ring buffer may serve recent replay, but durable event/snapshot storage handles restart and cursor gaps.

A2A/multi-agent delegation is deferred. If introduced, each delegated child is a normal sub-run/token with parent run ID, profile/capability identity, provenance, approval context, and effects. No second untracked execution model is allowed.

## 14. UI, packages, and embedding

Use a single React + TypeScript application shell that can be served as a web SPA and packaged in Tauri v2. Use React 19 where compatible, assistant-ui integration, shadcn/Radix/Tailwind conventions where selected, and CSS isolation suitable for embedding. `@raxtor/react` must expose a provider/runtime, conversation components, workflow/approval/artifact views, and transport configuration without leaking server internals. **[SUPERSEDED: Option C — `@raxor.ai/react` headless on `@ag-ui/client` (CopilotKit patterns, no CopilotKit, no components); assistant-ui/xyflow/lucide only in `packages/raxor-ui` (`@raxor.ai/ui`, `<RaxorChat/>`); no Tailwind/shadcn, `--rx-*` CSS vars; dialog shell with no sidebar (tiny header, popup card dialogs, title truncation, overflow menu). See Revision.]**

`@raxtor/ui` must provide the CLI entry point (`packages/raxor-ui-cli/` with `"name": "@raxtor/ui"`) so `npx @raxtor/ui` works. Publishing to npm under `https://www.npmjs.com/settings/raxtor/packages` via GitHub Actions OIDC/trusted publishing is first-release scope. **[SUPERSEDED: org is `raxor.ai` (npmjs.com/settings/raxor.ai/packages); `@raxor.ai/ui` is the component library; CLI is `@raxor.ai/cli` (`npx @raxor.ai/cli`, LI decision 2026-12-24); nothing published yet, first publish needs LI npm auth. See Revision / RELEASE-SETUP.md.]** Do not invent a second incompatible protocol for embedding. Tauri-specific IPC may be defined using RIGA as a reference, but it is a local transport optimization to `raxor-server`, not ACP implemented in the React package.

**Mention/slash registry (recorded 2026-12-24, Wave B10).** Slash
commands come from two sources merged in one palette: local commands
(`/new`, `/dark`, `/light`, executed client-side) and agent commands
from ACP `available_commands_update` (name + description + optional
`input.hint`). Selecting an agent command inserts `/name ` plus the
hint as a *selected* `<hint>` placeholder in the composer (typing
replaces it; B10 workaround for the composer adapter, which cannot
prefill/select) and sending passes the literal text to the agent as
the prompt — RAXOR does not parse or execute agent commands.
Mentions (`@`) complete from three registries: profiles, agents, and
workspace files (bound workspace, capped list); selecting inserts a
directive reference into the prompt text. Neither registry is
persisted server-side; agent commands re-arrive via session updates
and the folded session state seed.

**Suggestions and voice (C4/C7 closed, LI 2026-12-24).** RAXOR
generates no follow-up suggestions: suggestion/recommendation cards
render only agent-sent `prompt_suggestions_update` (dismissible,
never auto-sent); the static empty-state starter chips are not
generated follow-ups. Duplex voice conversation is out for v1:
dictation (browser speech recognition, audio never reaches the
server) and read-aloud (browser speech synthesis) are separate
manual controls — no voice loop, no ACP voice channel, no
server-side ASR/TTS.

First desktop target is macOS. Windows/Linux builds are later. Offline mode means local-only stdio ACP + SQLite + local lake; the local architecture must permit it, but offline UX/sync/migration is deferred.

## 15. Repository and toolchain

Muse must implement and push source, configuration, migrations, documentation, and GitHub Actions directly to `https://github.com/haymant/raxor` (empty repository).

Recommended monorepo shape:

```text
apps/raxor-ui/           # [implemented: ~20-line thin shell]
apps/raxor-desktop/      # [implemented: Tauri v2, wraps web dist; excluded from pnpm workspace]
packages/raxor-react/    # [implemented: @raxor.ai/react, headless]
packages/raxor-ui/       # [implemented: @raxor.ai/ui component library <RaxorChat/>]
packages/raxor-ui-cli/   # publishes as @raxor.ai/cli (bin raxor-cli) **[LI decision 2026-12-24; ADR @raxtor/ui superseded]**
crates/raxor-server/
crates/raxor-workflow/
crates/raxor-core/
crates/raxor-protocol/
migrations/
e2e/
docs/
.github/workflows/
```

Use pnpm for JS/TS unless the repository has a compelling existing convention. Use uv only if Python is selected for a bounded tool. Use stable Rust supported by the chosen Tauri release and deployment environment; do not encode “Rust 1.100+ or Vercel Rust” as one runtime requirement. Pin toolchain versions in `rust-toolchain.toml`, package manager metadata, and lockfiles.

## 16. Scripts and CI

Provide documented scripts equivalent to:

```text
pnpm dev
pnpm dev:ui
pnpm dev:server
pnpm build
pnpm lint
pnpm typecheck
pnpm test
pnpm test:server
pnpm test:protocol
pnpm test:e2e
pnpm test:e2e:live-acp
pnpm db:migrate
pnpm db:migrate:status
pnpm build:macos
pnpm release:dry-run
```

GitHub Actions must include pull-request checks, SQLite/Postgres migration tests, unit/protocol tests, deterministic Playwright E2E, crates.io and npm (`@raxtor/*`) **[SUPERSEDED scope: `@raxor.ai/*`]** build/publish on explicit version tags via GitHub Actions OIDC/trusted publishing (Muse does not run manual publishes), Vercel web deployment after checks, macOS Tauri build, and a separately gated live ACP workflow using `ACP_TUNNEL_TOKEN`. Prefer npm trusted publishing/OIDC and existing GitHub/Vercel integration so a separate Vercel token is not mandatory. Apple signing/notarization secrets are required only for signed public release; an unsigned draft macOS artifact may be produced otherwise.

## 17. Muse execution order

**[STATUS 2026-12-24: steps 1–11 done locally and pushed (Waves 0–5 + UI/Petri/shell passes); step 12 workflows exist but registry/Vercel/macOS-signing execution is external-blocked on LI accounts/Mac; step 13 done via PAT helper. Remaining work is inventoried in `docs/WAVES.md`, not here.]**

1. Inspect the empty repository and create monorepo/toolchain files.
2. Add Rust workspace, protocol types, ACP v1 revision pin (with v2 feature gate), and deterministic ACP fixture.
3. Add migrations (including `capability_grants` and lease fencing) and CRUD tests for SQLite and Postgres.
4. Implement always-on auth, bootstrap/admin API-key CRUD, health/readiness, and security boundaries.
5. Implement ACP `stdio` (mandatory for Tauri/local), `remote-ws`, and `remote-http` (Streamable HTTP) clients.
6. Implement ACP-to-AG-UI bridge and REST/OpenAPI side channels.
7. Implement conversations, sessions, runs, profiles, archive/restore, approvals, capability grants, artifacts, and lake CRUD.
8. Implement Petri schema, reducer/projection, event cursor/snapshot replay, leases/fencing, effect ledger, retries, and cancellation.
9. Implement local in-process (Axum/SQLx) and hosted stateless workflow adapters without weakening shared semantics.
10. Implement `raxor-ui`, `@raxtor/react`, workflow/approval/artifact views, and `@raxtor/ui` CLI.
11. Add deterministic server/UI E2E; add separately gated live Dev Tunnel E2E.
12. Add npm (`@raxtor/*`), crates.io, Vercel, and macOS workflows; run release dry run.
13. Commit and push all source/config/workflow changes directly to GitHub.

At each step, document missing external contracts rather than silently inventing protocol behavior.

## 18. Testing and acceptance criteria

CI must prove ACP fixture conformance, JSON-RPC correlation/error behavior (including batch rejection), AG-UI SSE shape, REST CRUD, migrations on SQLite/Postgres, API-key authorization (including local bootstrap auth), archive/restore, profile versioning, workspace containment, artifact lake safety, approval idempotency and session-scoped `capability_grants`, event replay/cursor-gap snapshots, effect idempotency, lease recovery/fencing, retry/backoff, cancellation, fan-out/merge/join projection, deterministic workflow reduction, and UI rendering of text/tool/approval/workflow events.

The live test, when `ACP_TUNNEL_TOKEN` and endpoint configuration exist, must verify authenticated remote ACP initialize/session/prompt/update/cancel behavior and end-to-end delivery through `raxor-server` to AG-UI. It must not be required for ordinary pull requests.

First-release deliverables are `raxor-server` with `stdio` (mandatory Tauri/local) and authenticated remote ACP (`remote-ws` + `remote-http`); AG-UI `/ag-ui`; versioned REST/OpenAPI; SQLite/Postgres migrations; CRUD/archive/restore; editable profiles; Allow Once/Always Allow/Deny with `capability_grants`; lake-backed manual artifact CRUD; canonical Petri schema/projection; event replay; effect/lease/retry foundations; `raxor-ui`; `@raxtor/react`; `@raxtor/ui`; deterministic E2E; gated live ACP integration; CI-driven npm/crates.io publishing; Vercel web deployment; and macOS build automation. **[STATUS: all delivered locally except live-tunnel verification, registry publishing, Vercel deployment, and signed macOS build (external, RELEASE-SETUP.md); names per Revision (`@raxor.ai/*`, plus `@raxor.ai/ui` library). Test counts at HEAD: cargo 35 runnable + 2 ignored live-gated, Playwright 19.]**

## 19. Secondary-review reconciliation checklist

The following points are intentionally explicit because they were missing or ambiguous in earlier drafts:

- dedicated `crates/raxor-workflow` boundary;
- event/effect ledger and idempotency keys;
- durable worker leases (`fencing_epoch`) and startup reconciliation;
- priority lanes, concurrency limits, memory/VRAM preflight, and retry policy;
- deterministic versus semantic node classification;
- detached/reattachable headless daemon and ring-buffer/durable replay;
- dynamic macro/micro fan-out, merge, and join policies;
- durable approval replay and exact session-scoped `Always Allow` (`capability_grants`);
- RIGA-style workspace/worktree containment and read-only versus mutating tool classes;
- MCP limited to agent/tool/workflow operations;
- ACP/AG-UI boundary corrected in favor of ACP server-to-agent and AG-UI UI-to-server;
- A2A explicitly deferred but assigned the same provenance model;
- Vercel persistent-process boundary retained;
- `@raxtor` npm scope aligned **[SUPERSEDED: `@raxor.ai`, LI-reserved org]** and CI-owned publishing via GitHub Actions OIDC;
- always-on auth with local bootstrap/admin keys;
- ACP `stdio` for Tauri/local and Streamable HTTP + WebSocket for remote/web.

These foundations do not require every advanced UI or scheduler optimization in the first milestone. They require stable schemas, interfaces, persistence fields, deterministic fakes, and conformance tests now so future implementation does not require a protocol or database redesign.