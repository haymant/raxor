# E2E
- `pnpm --filter @raxor/e2e test` — deterministic headless E2E: real
  raxor-server + fake ACP agent, AG-UI SSE + approval interrupt/resume.
  Requires `cargo build -p raxor-server -p raxor-fake-agent` first.
- `pnpm --filter @raxor/e2e test:browser` — Playwright browser E2E of the
  chat UI (login, streamed text + tool call, approval card Allow Once)
  against the same fake-backed server. One-time browser download:
  `pnpm --filter @raxor/e2e exec playwright install chromium`.
  Runs in CI as the `browser` job.
