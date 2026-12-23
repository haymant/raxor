# Progress

Counts are exact and only claim tests actually run on the build VM
(one cargo job at a time, CARGO_BUILD_JOBS=2).

## Wave 0 — scaffold — DONE (local)
- Monorepo: Rust workspace (raxor-core/protocol/workflow/server/fake-agent),
  pnpm workspace (apps/raxor-ui, packages/raxor-react=@raxtor/react,
  packages/raxor-ui-cli=@raxtor/ui, e2e), migrations/, docs/ (ADR+review+UI spec),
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
