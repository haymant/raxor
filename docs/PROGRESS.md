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
