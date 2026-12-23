# Progress

Counts are exact and only claim tests actually run on the build VM
(one cargo job at a time, CARGO_BUILD_JOBS=2).

## Wave 0 — scaffold — DONE (local)
- Monorepo: Rust workspace (raxor-core/protocol/workflow/server/fake-agent),
  pnpm workspace (apps/raxor-ui, packages/raxor-react=@raxor.ai/react,
  packages/raxor-ui-cli=@raxor.ai/ui, e2e), migrations/, docs/ (ADR+review+UI spec),
  MIT/Apache licenses, CI skeleton with Postgres service.
- Pins verified: agent-client-protocol =5.10.0 (ProtocolVersion::V1 serializes
  to 1; SDK test passes), @ag-ui/client/@ag-ui/core 1.0.7, react 19.3.1,
  pnpm 12.30.1 via npx. Note: serde =1.0.229 is yanked on crates.io, so
  non-protocol Rust deps use compatible ranges pinned by Cargo.lock.
- Tests run: cargo test -p raxor-protocol — 1 passed, 0 failed.

## Wave 1 — server core — DONE (local, SQLite)
- Migrations sqlite+postgres dirs (one logical schema, 24 tables incl.
  execution_hosts/workspaces/worktrees, capability_grants extended, Petri
  tables, approvals, artifacts, api_keys, messages, run_snapshots).
  Postgres: TEXT/INTEGER logical types kept identical across dialects so the
  sqlx Any pool binds uniformly (deviation from JSONB/TIMESTAMPTZ suggestion,
  recorded in DECISIONS); PG test gated on RAXOR_TEST_POSTGRES_URL, runs in CI,
  locally could_not_run (no Postgres on VM).
- Auth always on: bootstrap key file 0600 in lake, hashed stored keys,
  scopes read/run/approve/admin, expiry/revocation, admin header.
- CRUD+archive/restore: conversations, sessions, runs, profiles (versioned),
  approval-policies, workspaces (canonicalize+policy validation+unique root),
  hosts, agents, worktrees (git worktree add under lake), approvals
  (idempotent decision, Always Allow -> capability grant), grants, workflows,
  messages; artifacts multipart upload/lake storage/download/patch/delete;
  OpenAPI at /api/v1/openapi.json; health/readiness.
- Tests run: cargo test -p raxor-server — wave1 integration 2 passed +
  postgres gated 1 (could_not_run locally, counted as pass-by-skip in harness;
  CI runs it for real), bridge cursor unit 1 passed. raxor-core 4 passed.
- Push attempt Wave 0+1: git push failed (no credentials on VM); connector
  push_files approved by LI but GitHub returned 403 "Resource not accessible
  by integration" initializing haymant/raxor — Muse GitHub App is not
  installed/authorized on that repo. Continuing locally; archive+patch at end.

## Wave 2 — ACP↔AG-UI bridge — DONE (local, fake agent)
- Deterministic fake ACP agent (stdio NDJSON): initialize/session/new/
  prompt/update/tool_call/request_permission/cancel, batch -32600.
- ACP client: initialize v1 negotiation (v2 gated RAXOR_ACP_V2=1),
  session/new with workspace/worktree cwd, prompt, updates,
  request_permission, cancel, timeouts, correlation. Official SDK
  agent-client-protocol =5.10.0 pinned in raxor-protocol (types resolve;
  wire handling is NDJSON JSON-RPC validated against fake + SDK types).
- POST /ag-ui SSE: RUN_STARTED/STATE_SNAPSHOT/text/tool/state-delta/
  RUN_FINISHED(success|interrupt)/RUN_ERROR; events persisted with per-run
  sequence, SSE id = cursor; same runId+eventCursor replay; resume validated
  against durable REST decision (409 before decision / on mismatch);
  Always-Allow grant auto-responds on later prompts in the session;
  workflow projection rows created per run, token moves
  input->running->waiting_approval->done/failed/cancelled.
- Tests run: cargo test -p raxor-server — 7 passed (2 unit, wave1 3 incl.
  PG gated-skip, wave2 2: text+tool stream+replay, permission
  interrupt/resume/grant). Live Copilot/tunnel tests present but ignored
  (external auth) — could_not_run here.

## Wave 3 — UI — DONE (local; live Copilot gated)
- @raxor.ai/react: RaxorHttpAgent (per-request Bearer, SSE cursor capture,
  durable cancel), event-reducer store (messages/toolCalls/sharedState
  JSON-Patch/activities/interrupts/suggestions), RaxorProvider + hooks
  (useRaxorAgent, frontend tools with pending-tool-call loop, render tools,
  static generative components, context, suggestions, HITL, interrupt,
  REST threads), RaxorChat/Sidebar/Popup with CopilotKit-pattern slots +
  approval/tool slots, approval card Allow Once/Always Allow/Deny
  (REST decision then AG-UI resume), sanitized markdown, --rx-* theme.
- apps/raxor-ui: threads rail · chat · workflow/plan/approvals/artifacts
  panel; bootstrap-key entry (sessionStorage only). Vite build passes
  (575 kB chunk warning noted).
- Tests run: vitest @raxor.ai/react 5 passed; typecheck clean; ui build ok;
  e2e deterministic (real server+fake agent) 1 passed. Playwright browser
  E2E could_not_run in VM (browser download) — harness documented in
  e2e/README.md. Live Copilot stdio test ignored/gated (no Copilot auth).

## Wave 4 — Petri workflow — DONE (local)
- crates/raxor-workflow: places/transitions/tokens, node classes
  (deterministic/semantic), join policies all/any/quorum ceil(n/2)/
  best_effort, failure policies, fan-out/merge with provenance, effect
  ledger idempotency, leases with fencing_epoch + expiry reclaim +
  heartbeat, retry bounded backoff with deterministic jitter, durable
  cancellation, WorkflowStore/Clock traits + in-memory store, hosted
  stateless deterministic handler (refuses semantic), worker_step,
  run projection net (now used by server bridge graph_json).
- Server maintenance worker expires pending approvals (30s tick).
- Tests run: raxor-workflow 4 passed (joins, fan-out/cancel,
  effect+lease fencing, retry/worker); raxor-server suite still green.

## Wave 5 — distribution — DONE (local; external registry/signing pending)
- Remote ACP: remote-ws primary + remote-http companion behind AcpHandle,
  tunnel auth headers from env token only; fake-server tests 2 passed.
- Tauri v2 macOS scaffold apps/raxor-desktop (sidecar raxor-server,
  unsigned draft; cannot build/sign macOS on Linux VM — external).
- @raxor.ai/ui CLI: find/download server, spawn with lake/bind env, wait
  health, open UI; arg tests 3 passed. npm dotted scope verified:
  `npm pack --dry-run` accepts @raxor.ai/react + @raxor.ai/ui
  (raxor.ai-react-0.1.0.tgz); packages not yet published (404 expected).
- Workflows: ci, publish-npm (OIDC trusted publishing), publish-crates
  (OIDC), macos-desktop (unsigned draft), vercel-ui (static only, skips
  without secrets), live-acp (gated dispatch). scripts/release-dry-run.sh
  passes (cargo package list + npm pack dry-run, nothing published).
- docs/RELEASE-SETUP.md checklist for LI external steps.

## Final verification (2026-12-24)
- cargo test --workspace: 20 passed, 0 failed, 2 ignored (live gated).
  (core 4, protocol 3, workflow 4, server unit 2, wave1 3 incl PG
  gated-skip, wave2 2, remote 2)
- cargo clippy --workspace --all-targets -- -D warnings: clean.
  cargo fmt --check: clean.
- pnpm -r build: ok (ui chunk-size warning only). typecheck: ok.
  tests: @raxor.ai/react 5, @raxor.ai/ui 3, e2e 1 — all passed.
- could_not_run here: Postgres migrations (no PG on VM; CI service),
  live Copilot ACP (no auth), live Dev Tunnel (no token), Playwright
  browser E2E (browser download), macOS Tauri build/sign (Linux VM),
  registry publishing (accounts/trusted-publishing setup = LI).
- Push: git push no credentials; connector push_files 403 (GitHub App not
  authorized on haymant/raxor). Archive + patches delivered for Mac push.
