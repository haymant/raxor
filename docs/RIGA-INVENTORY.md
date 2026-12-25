# RIGA inventory — Wave R0 (WORKFLOW-ADR §10.2)

**Status:** R0 inventory + contract freeze; R1/R2 since
implemented (see §8). RIGA was inspected read-only and is
untouched; no RIGA crate is a RAXOR dependency. This document records provenance, modules,
dependencies, tests, and a reuse/wrap/adapt/rewrite decision with
an owner for every candidate, per the R0 exit criteria. The
contracts these decisions target live in `crates/raxor-execution`
(`TaskExecutor` / `ToolExecutor` / `DeterministicHandler` /
`ResourceMonitor` / `UsageRecorder`, serializable boundary types,
fake-executor lifecycle contract tests).

## 1. Provenance and license

| Field | Value |
|---|---|
| Repository | `https://github.com/haymant/riga` |
| Reviewed commit | `7f0bc6e90f76d050876434d463be0916d47f27a0` (2026-12-22, "fix(riga): preserve partial Responses stream output") |
| License | MIT, Copyright (c) 2026 Haymant (`LICENSE` at repo root; workspace `license = "MIT"`) |
| Version | workspace `0.1.14`, Rust edition 2024 (shell crate 2021), `unsafe_code = "forbid"`, clippy all/correctness deny |
| RAXOR license | MIT OR Apache-2.0 — MIT code may be copied/adapted with the copyright + permission notice preserved; every future port must keep attribution and name its RIGA origin file/commit in the module header (§10) |
| Size at baseline | ~43.7k lines Rust/TS across crates/packages/demo (see §2) |

Same owner (Haymant) for both repositories, so there is no
third-party provenance blocker; the constraint is architectural,
not legal: RIGA state-store types must never become RAXOR primary
keys or canonical state (R0 exit criterion), and RAXOR remains
authoritative for conversations, workflow definitions/runs,
permissions, artifacts, effects, events, and measurement (§1).

## 2. Module inventory

Line counts are source lines at `7f0bc6e` (`.rs`/`.ts`/`.tsx`,
excluding `node_modules`).

### 2.1 `crates/riga-kernel` (1,834 lines) — transport-free kernel

Deps: `rig-agent`/`rig-core` `=0.43.0` (pinned), `futures-util`,
`serde`/`serde_json`, `thiserror`, `tokio` (macros/rt only).

| Module | Lines | What it is | Coupling |
|---|---:|---|---|
| `lib.rs` | 14 | `PROTOCOL_VERSION = 1`, module map | — |
| `agent.rs` | 72 | `Agent`/`Health` embedding facade for hosts | none (thin) |
| `events.rs` | 296 | `RigaEvent` vocabulary, envelope, evidence/knowledge nodes | own types only |
| `state.rs` | 254 | `Scenario` (work profile), `Session`, `RunRecord`/`RunState` transitions, `RigaError` | session-store shape |
| `task.rs` | 629 | Durable `TaskTree`: root/spawn/settle, depth, children, `Graph`/`Plan`/`TodoList` | task ids are RIGA-owned strings |
| `policy.rs` | 167 | `ToolRisk::for_tool`, `ToolPolicy::evaluate/authorize`, approval decisions | pure; **unknown tools classify ReadOnly** (see §4) |
| `persistence.rs` | 241 | `SessionStore` (JSON files), `EventJournal` (append + `after_sequence`) | filesystem layout is RIGA's |
| `rig_compat.rs` | 161 | Rig stream items -> `RigaEvent` conversion | `rig-core` types |

### 2.2 `crates/riga-server` (18,722 lines) — authenticated HTTP/WS adapter

Deps: `axum` 0.8 (ws/multipart), `llama-cpp-2`/`llama-cpp-sys-2`
0.1.158 (GGUF, `common`+`openmp`; `cuda`/`metal` features),
`rig-agent`/`rig-core`/`rig-rmcp` `=0.43.0`, `rmcp` `=2.0.0`
(MCP client), `reqwest`, `sqlx` 0.8 (sqlite/postgres), `aes-gcm`,
`sha2`, `glob`, `walkdir`, `encoding_rs`, `async-stream`,
`tower-http`, `tokio-util`, unix `nix` (process/signal).

| Module | Lines | What it is | Coupling |
|---|---:|---|---|
| `ws.rs` | 9,214 | The agent runtime: provider request/tool-call loop (OpenAI-compatible + Responses + local GGUF), structured tool dispatch (`read`/`write`/`edit`/`bash`/`shell`/…), subagent dispatch (`task` tool, sibling concurrency, depth bound, read-only subagent model), approval authorization, cancellation flag+notify threaded through subagents, local tool-call text parsing/repair, usage recording hooks, evidence/knowledge outcome log | **Tightly coupled**: WebSocket protocol, `Scenario`, internal events, profile catalog, secure store, usage store all meet here. Do not lift whole (§10.1) |
| `local_model.rs` | 1,789 | GGUF download (pinned SHA-256), llama.cpp context, GPU auto-fit (`fit_params` with per-device safety margin, CPU fallback), context/KV sizing | `llama-cpp-2` FFI; platform/backend-specific |
| `ipc.rs` | 1,708 | Tauri IPC command surface | RIGA app identity |
| `catalog.rs` | 1,661 | Provider/model catalog + `AgentProfile` set (`explore`/`plan`/`review` read-only, mutating profiles; tool allowlists, `read_only`, system rules) | profile catalog is RIGA-owned config |
| `lib.rs` | 1,502 | HTTP routes, auth, session/run management | RIGA persistence + protocol |
| `secure_store.rs` | 551 | AES-256-GCM JSON secure store (provider keys, usage records) | RIGA app state; §10.1 do-not-import |
| `usage.rs` | 546 | Per-request `TokenUsageRecord` (provider/model/API, input/output/cached, budgets, `UsageAccountingSource` = provider_reported/tokenizer_counted/estimated, completeness flags in stats, stable cursor pagination, idempotent append) | persists via secure store; field semantics are the reusable part |
| `files.rs` | 506 | Workspace browsing + git ops, path-escape rejection | session worktree model |
| `workspace.rs` | 459 | Per-session git worktrees (`riga/<session>` branch) | RAXOR already has workspaces/worktrees |
| `mcp.rs` | 452 | MCP client runtime (`rmcp`), tool schema merge/translation (OpenAI + Responses shapes) | RAXOR has frontend-MCP server; client side is new |
| `opencode.rs` | 264 | Supervises `@rigai/opencode` Responses adapter process | adapter-specific |
| `health_stdio.rs` | 52 | Stdio MCP health helper | trivial |
| `build.rs` | 179 | Copies llama.cpp/ggml shared libs next to binaries (cuda) | build-machine specific |

### 2.3 `crates/riga-cli` (12,167 lines) — TUI/CLI adapter

Deps: `riga-kernel`, `riga-server`, `clap`, `crossterm`,
`ratatui`, `pulldown-cmark`, `base64`. Modules: `app.rs` (5,081,
TUI state machine), `ui.rs` (3,660), `model.rs`, `transport.rs`,
`main.rs`, `report.rs`, `template.rs`, `markdown.rs`, `input.rs`,
`terminal.rs`. A second user-facing application — §1/§10.1: not
imported into RAXOR core.

### 2.4 `crates/riga-shell` (274 lines)

Tauri desktop-shell startup helpers (GTK/WebKitGTK env). Native
shell concern; RAXOR desktop is `apps/raxor-desktop`.

### 2.5 TypeScript packages

| Package | Lines | What it is |
|---|---:|---|
| `packages/assistant-ui` (`@rigai/assistant-ui` 0.1.14, MIT) | 7,768 | Reusable chat surface: transcript, tool timeline, composer, model manager, protocol/http/tauri entry points. Deps: `lucide-react`, `react-markdown`, `remark-gfm`; peers react 19, optional `@tauri-apps/api` |
| `packages/opencode` (`@rigai/opencode` 0.1.0, MIT) | 2,032 | OpenAI Responses-compatible stateful HTTP adapter over `@opencode-ai/sdk` |
| `demo/` | ~557 | Tauri demo app wiring assistant-ui + server |

Root: npm workspaces, vitest, `skills/` (code-review, rundeck,
test-plan), `schemas/v1`, `scripts/` (lint, e2e, package-boundary
check, version sync).

## 3. Test coverage at baseline

Counted at `7f0bc6e`, not re-run in R0 (read-only inventory):

- Rust: **338** `#[test]`/`#[tokio::test]` functions. Heaviest:
  `ws.rs` 110, `riga-cli/app.rs` 52, `cli/ui.rs` 23,
  `catalog.rs` 19, `local_model.rs` 19, kernel total 36
  (`task.rs` 10, `events.rs` 5, `rig_compat.rs` 5, `state.rs` 6,
  `policy.rs` 4, `persistence.rs` 4, `agent.rs` 2),
  `usage.rs` 6, `secure_store.rs` 7, `workspace.rs` 7, `ipc.rs` 9.
- TypeScript: **14** test files, ~**118** `it`/`test` cases
  (assistant-ui incl. protocol conformance + websocket; opencode
  server/events/config).
- Notable semantics already pinned by RIGA tests and worth
  preserving as RAXOR contract fixtures: usage cursor pagination
  stability, null-not-zero unavailable counts, tokenizer-counted
  aggregates, idempotent usage append, content-free usage
  serialization; local-model fit/fallback; subagent model choice
  (read-only only); tool allowlist intersection.

Gap vs RAXOR needs: no tests for RAXOR-shaped lifecycle
(start/attach cursor/cancel/inspect/resume_gate), gate
authorization ownership, unknown-effect reconciliation, or
resource sampling — those are RAXOR contract tests
(`crates/raxor-execution/tests/contract.rs`), written before any
port, per §10.1 ("first capture behavior in contract tests").

## 4. Known defects / do-not-port items

- **Zero elapsed times**: `ws.rs` emits `elapsed_ms: 0` for task
  status events (running and terminal). §10.1: do not port as
  measurement; R4 replaces with monotonic timing + unknown-aware
  semantics. RAXOR contracts model unknown as `None`, never 0.
- **Unknown tool = read-only**: kernel `ToolRisk::for_tool`
  defaults unknown (MCP/future) tools to `ReadOnly`. Opposite of
  RAXOR conversion policy (§6.2: unknown = external
  non-idempotent + review). Any policy port must invert this
  default and re-test.
- **Monolith coupling**: provider loop, subagents, approvals,
  usage, and evidence share `ws.rs` state (`Scenario`, internal
  events, catalog). Extracting behavior requires the contract
  boundary first; compiling ≠ liftable (§10.1).
- **Own persistence/identity**: JSON session store, event journal
  files, AES-GCM secure store, provider catalog store, Tauri IPC
  and CLI/TUI duplicate RAXOR conversations/profiles/auth/UI.
  §10.1: do not import as RAXOR core.

## 5. Candidate decisions (reuse / wrap / adapt / rewrite)

Owner = RAXOR-side owner of the decision and its follow-up wave.
"Reuse" = take as-is behind the contract; "wrap" = keep RIGA code
behind an adapter process/crate boundary; "adapt" = port
semantics/field shapes into RAXOR-owned code with attribution;
"rewrite" = RAXOR implementation from the contract, RIGA as
reference only. **No bulk copy and no new cross-repository
dependency in R0** — every row below is a decision, not yet code.

| # | Candidate (RIGA source) | Decision | RAXOR home / contract | Owner | Wave |
|---|---|---|---|---|---|
| 1 | Provider request/tool-call loop + structured dispatch (`ws.rs`, `rig_compat.rs`) | **Adapt** only where ACP lacks the capability; preserve provider specifics inside an adapter | `TaskExecutor`/`ToolExecutor` adapter in `raxor-server` | execution | R1 |
| 2 | Subagent dispatch: bounded nesting, parallel siblings, child cancellation, read-only subagent model (`ws.rs`, kernel `task.rs`) | **Adapt** semantics into workflow child tasks / ACP task adapters; parent/child, policy, failure map to RAXOR records | `TaskExecutor` child events + server task records | execution | R2 |
| 3 | Tool allowlists, read-only vs mutating profiles (`catalog.rs` `AgentProfile`, `ws.rs` allowlist intersection) | **Adapt** as inputs to RAXOR policy evaluation; never an independent authorization source; invert unknown-tool default (§4) | server policy + `ToolRequest.capabilities` | execution | R2 |
| 4 | Tool risk classification (`kernel/policy.rs`) | **Adapt** vocabulary (read-only/workspace-write/process/network/destructive/capability-change); rewrite default + evaluation under RAXOR approvals | server policy | execution | R2 |
| 5 | Session/profile/history behavior (`state.rs`, `persistence.rs`) | **Rewrite** (reference only): RAXOR conversations/messages/branches/ACP sessions/profiles stay canonical; no RIGA session-store import | existing RAXOR stores | server | — |
| 6 | Per-request token usage (`usage.rs` record/source/completeness/pagination) | **Adapt** field semantics + accounting rules; persist in RAXOR usage/event tables keyed to task/run; dedup by record id | `UsageRecorder`/`UsageRecord` | execution | R3 |
| 7 | Local GGUF fit to free GPU memory + CPU fallback + safety margin (`local_model.rs`) | **Wrap** initially (adapter-local preflight), adapt after audit + platform tests; not general telemetry/scheduling | `ResourceMonitor` + local-model adapter preflight | execution | R4 |
| 8 | MCP client runtime + tool schema translation (`mcp.rs`, `rmcp`) | **Adapt** behind `ToolExecutor` if/when RAXOR needs MCP-client tools beyond ACP/frontend-MCP | `ToolExecutor` adapter | execution | R2 |
| 9 | OpenCode Responses adapter (`packages/opencode`, `opencode.rs`) | **Wrap** as an external adapter process only if a non-ACP OpenCode mode is wanted; ACP `opencode acp` already exists in RAXOR | `TaskExecutor` adapter | execution | R1 |
| 10 | Workspace file browsing / git ops (`files.rs`), per-session worktrees (`workspace.rs`) | **Rewrite**/skip: RAXOR workspaces/worktrees/files already exist; borrow path-escape checks as test ideas | existing RAXOR routes | server | — |
| 11 | Event vocabulary + journal replay (`events.rs`, `persistence.rs` `after_sequence`) | **Adapt** cursor/replay idea (already in `ExecutorCursor`); RAXOR event envelope (§8.2) stays canonical | `raxor-execution` + server events | execution | R0 done |
| 12 | Task tree record (`kernel/task.rs`) | **Adapt** parent/child/depth/settle semantics into RAXOR `tasks` records; RIGA ids never become RAXOR keys | server `tasks` + `TaskStatus.child_task_ids` | execution | R2 |
| 13 | Evidence/knowledge outcome log (`ws.rs`, `events.rs` nodes) | **Rewrite** as workflow provenance/activity projection if wanted; not an execution dependency | workflow UI/events | workflow | post-R2 |
| 14 | RIGA UI (`packages/assistant-ui`, demo), CLI/TUI (`riga-cli`), Tauri shell/IPC (`riga-shell`, `ipc.rs`) | **Do not import** (§10.1): duplicates RAXOR UI/app identity | — | — | — |
| 15 | JSON secure store + provider config store (`secure_store.rs`, `catalog.rs` store side) | **Do not import**: RAXOR secrets are references; profiles/auth already owned | — | — | — |
| 16 | Task elapsed values (`elapsed_ms: 0`) | **Do not port** (§4); R4 monotonic timing | `ResourceMonitor`/measurement | execution | R4 |
| 17 | Skills (`skills/`: code-review, rundeck, test-plan) | **Reuse** as content if wanted, with attribution; not code | RAXOR skills | workflow | anytime |

## 6. Contract freeze (R0 deliverable)

`crates/raxor-execution` (new, dependency-light: serde,
serde_json, thiserror, tokio):

- `TaskExecutor`: `start` / `attach(handle, after_cursor)` /
  `cancel` / `inspect` / `resume_gate`, immutable `TaskRequest`
  context (task/run/conversation ids, profile revision,
  workspace/worktree, capabilities, resource request, deadline,
  idempotency key), stable-cursor `ExecutorEvent` stream,
  opaque versioned `checkpoint_ref`, typed `ExecutorError`
  (incl. `UnknownEffect`, `NotResumable`), gate decisions that
  must name the deciding actor.
- `ToolExecutor`: `ToolSpec` (effect class), capability-scoped
  `ToolRequest`, typed `ToolResult` states (incl. denied,
  unknown-effect).
- `DeterministicHandler`: `HandlerSpec` + bounded `execute`,
  separate from async semantic executors (§9.3).
- `ResourceMonitor`: scoped samples, unknown = `None` + validity,
  never zero-as-unknown; child-pid-tree scope only when safely
  identifiable.
- `UsageRecorder`: idempotent by `usage_id`, accounting source +
  completeness preserved, missing counts stay `None`.
- `fake` module: scripted `FakeTaskExecutor` (tool call, child,
  usage, gate park, failure/retry-request, hang/deadline),
  `FakeToolExecutor`, `FakeDeterministicHandler`,
  `FakeResourceMonitor`, `InMemoryUsageRecorder`.
- Contract tests (`tests/contract.rs`, public API only): event
  order + cursor replay, idempotent start, gate approve/deny +
  self-approval rejection + wrong-gate error, cancel propagation
  to children, deadline timeout, failure + retry request, unknown
  handle errors, depth bound, tool capability denial, handler
  failure, resource unknown, usage dedup, serialization
  round-trips.

Not in R0: any server adapter wiring (R1: ACP first), any RIGA
code movement, resource sampling implementation (R4), admission
planning (R5). The deterministic engine keeps running without
RIGA or any external agent (R6 criterion, already true via
Slice 1/Pilot fakes).

## 7. R0 exit criteria check (§10.2)

- [x] Exact RIGA commit, license, module provenance, dependencies,
  test coverage recorded (§1–§3).
- [x] Provider adapters, tools, subagent dispatch, cancellation,
  workspace access, session/history, usage, local-model loading,
  persistence inventoried (§2, §5).
- [x] `TaskExecutor`/`ToolExecutor`/`ResourceMonitor`/
  `UsageRecorder` (+ `DeterministicHandler`) contracts defined
  before moving code (§6).
- [x] Adapter contract tests: start, event order, timeout,
  cancellation, failure, retry request, child tasks, tool result,
  usage, resume/attach (§6).
- [x] Every candidate marked reuse/wrap/adapt/rewrite (or
  do-not-import) with an owner (§5).
- [x] No bulk copy, no new cross-repository dependency, RIGA
  untouched; no RIGA state-store type is a RAXOR key or canonical
  state (contracts use RAXOR ids + opaque checkpoint refs).

## 8. R1/R2 provenance record (copied/adapted modules)

LI direction: no RIGA crates as dependencies; create new RAXOR
crates copying required RIGA code in with attribution/provenance
headers (MIT, Copyright (c) 2026 Haymant, baseline `7f0bc6e`).

| RAXOR module | RIGA source | Treatment |
|---|---|---|
| `crates/raxor-server/src/acp_executor.rs` (R1) | — (RAXOR ACP path + R0 contracts) | New code; no RIGA copy. Session labelling, gate/cancel semantics per §10 R1. |
| `crates/raxor-agent/src/task_tree.rs` (R2) | `crates/riga-kernel/src/task.rs` | Adapted: TaskState/TaskTree spawn/depth/settle + MAX_TASK_DEPTH=2/MAX_TASK_FANOUT=4 defaults. Changes: caller-supplied RAXOR ids (no `task-N` minting), configurable limits, profile/workspace/allowlist record fields, descendants(). Graph/Plan/TodoList not copied. |
| `crates/raxor-agent/src/policy.rs` (R2) | `crates/riga-kernel/src/policy.rs`; `crates/riga-server/src/catalog.rs` (AgentProfile + explore/plan/build/review data); `crates/riga-server/src/ws.rs` (`allowed_tools_for`, `profile_tool_permission`) | Adapted with unknown-tool default inverted (Unknown = approval-gated, mutating for read-only), read-only stripping of write/dispatch/grant tools, caller-allowlist intersection, RAXOR capability mapping. |
| `crates/raxor-agent/src/dispatch.rs` (R2) | `crates/riga-server/src/ws.rs` (sibling concurrent dispatch, `dispatch_subagent` depth bound, shared cancellation, child-failure preservation) | Semantics adapted over `raxor_execution::TaskExecutor`; explicit join policies (all_or_nothing/collect_all/first_success), bounded concurrency semaphore, executor-cancel propagation. Provider loop/tool execution not copied (ACP provides it). |
| `crates/raxor-agent/src/lib.rs` anchors/records (R2) | — | New RAXOR code over normalized task/tool records. |

Not copied: RIGA provider/tool loop, local-model GGUF, session/
secure stores, UI/CLI/Tauri, zero elapsed times. RIGA tree
remains read-only and unmodified.

## 9. R3 provenance record

| RAXOR module | RIGA source | Treatment |
|---|---|---|
| `crates/raxor-execution/src/usage.rs` (R3) | `crates/riga-server/src/usage.rs` | Adapted: per-request record fields, accounting source, per-field completeness, null-not-zero, stable `(timestamp_ms, id)` cursor pagination clamped to 25, idempotent append by id. Changes: RAXOR dimension ids (task/provider-run/workflow-run/template/conversation) instead of RIGA session/scenario; explicit delta-vs-snapshot semantics (snapshots never summed); completeness re-derived server-side; provider/model breakdown + cross-dimension reconciliation. RIGA secure-store persistence not copied — RAXOR `usage_records` table (migration 0014). |

## 10. R4 provenance record

| RAXOR module | RIGA source | Treatment |
|---|---|---|
| `crates/raxor-execution/src/local_model.rs` (R4) | `crates/riga-server/src/local_model.rs` (`FIT_MARGIN_BYTES`, `requested_context`, `resolve_context`, fit-or-CPU-fallback) | Adapted as pure preflight over measured inputs: 1.5 GiB default margin (configurable), context clamps, partial-layer offload estimate, CPU fallback, unknown-sensor refusal. No llama.cpp FFI/download/engine copied; preflight claims no per-task GPU use. |
| `crates/raxor-execution/src/timing.rs` (R4) | — (RIGA `elapsed_ms: 0` explicitly not ported) | New: monotonic+epoch, segments, overlap rollups, critical path. |

## 11. R5/R6 record

R5 admission (`crates/raxor-execution/src/admission.rs`) and R6
export/import + flag default are new RAXOR logic; no RIGA code was
copied for them. Final parity/migration guidance:
`docs/MIGRATION.md`. RIGA tree remains read-only and unmodified;
no RIGA crate is a RAXOR dependency.
