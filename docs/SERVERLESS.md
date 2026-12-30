# Serverless parity — Vercel UI + Postgres server

Goal: RAXOR UI on Vercel, workflow engine server backed by
Postgres (Supabase), no behavioural divergence from local
beyond measured data (RSI utility, history).

## Shape

- **UI**: static SPA on Vercel (`vercel.json`, `.github/workflows/vercel.yml`).
  `VITE_RAXOR_SERVER` bakes the server URL; user can override in
  the connection dialog. Server must allow the Vercel origin via
  `RAXOR_SERVER_PUBLIC_ORIGIN=https://<project>.vercel.app`.
- **Server**: `raxor-server` container (`Dockerfile`) on any
  container/serverless host that allows long-lived SSE
  (Fly.io, Railway, Cloud Run, Render). Vercel Functions are not
  used for the server: ACP/LLM runs are long-lived streaming
  processes, which function timeouts break. This preserves the
  ADR (static UI on Vercel, server elsewhere) while giving
  serverless *parity*: same binary, same schema, same behaviour.
- **Database**: Postgres via `DATABASE_URL` (Supabase pooled
  connection string). Migrations `migrations/postgres/*` run on
  startup, same numbering as SQLite. `RAXOR_SERVERLESS=1`:
  lake dir defaults to `/tmp/raxor-lake` (ephemeral scratch
  only), bind uses `PORT`. Durable state must be in Postgres;
  artifacts/workspace files remain host-local features and are
  not part of serverless parity v1.

## Required secrets (owner setup)

Vercel (UI deploy, GitHub Actions secrets):
`VERCEL_TOKEN`, `VERCEL_ORG_ID`, `VERCEL_PROJECT_ID`;
repo variable `VITE_RAXOR_SERVER=https://<server-host>`.

Server host env:
`DATABASE_URL=postgresql://...` (Supabase, secret),
`RAXOR_SERVERLESS=1`, `RAXOR_ADMIN_API_KEY=<secret>`,
`RAXOR_SERVER_PUBLIC_ORIGIN=https://<project>.vercel.app`,
optional `RAXOR_REMOTE_ACP_URL`, LLM provider keys via profile
`env:` secret refs.

Never commit these; Secure Vault / host secret store only.

## RSI knowledge parity

Definitions are git-versioned (`examples/rsi-knowledge/`,
`RAXOR_RSI_KNOWLEDGE_DIR` checkout) — identical everywhere.
Utility/decay/archive state is DB (`rsi_knowledge_utility`,
migration 0032, SQLite+Postgres) — measured per deployment.
See `docs/RSI-COORDINATOR.md`.
