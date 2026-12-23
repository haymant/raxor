# E2E
- `pnpm --filter @raxor/e2e test` — deterministic headless E2E: real
  raxor-server + fake ACP agent, AG-UI SSE + approval interrupt/resume.
  Requires `cargo build -p raxor-server -p raxor-fake-agent` first.
- Browser (Playwright) E2E: not run in the build VM (browser download);
  harness plan: serve apps/raxor-ui against the same fake-backed server,
  paste bootstrap key, assert chat stream + approval card + Always Allow.
