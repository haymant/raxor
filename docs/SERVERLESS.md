# Serverless parity — Rust on Vercel (open-agents pattern, no Next.js)

Owner directive 2026-12-30: refer to vercel-labs/open-agents for
how Vercel builds coding agents serverlessly, but RAXOR is Rust.
No Next.js. Minimal change from the existing architecture.

## What open-agents actually does (legacy cf865e94, studied)

Three layers, three lifecycles:
1. Web app: auth, sessions, chat UI, streaming.
2. Agent workflow: durable execution (Vercel Workflow SDK,
   `"use workflow"` / `"use step"`, event-logged steps, survives
   crashes/redeploys, sleep without compute).
3. Sandbox VM: filesystem/shell/git/dev servers, snapshot
   hibernate/resume. **Agent runs outside the sandbox** and
   touches it only through tools. State in Postgres (Drizzle).

## RAXOR mapping — minimal change

RAXOR already has the equivalents; parity is wiring, not rewrite:

| open-agents | RAXOR existing | Gap |
|---|---|---|
| Web app | React UI `@raxor.ai/ui`, AG-UI SSE | deploy static UI (done) |
| Durable workflow | Petri workflow + runs/workflow_events in DB, reattach replay, orphan reconciliation | bounded-slice continuation (below) |
| Agent loop | direct-LLM loop + ACP client in `raxor-server` (Rust/Axum) | run it as Vercel Rust function |
| Sandbox VM | sandbox policy/executor (local), workspace tools | Vercel Sandbox REST backend |
| Postgres | SQLx Postgres migrations, same numbering as SQLite | Supabase `DATABASE_URL` |

### Transport: same Axum router, Vercel Rust runtime
`crates/raxor-server/src/bin/vercel.rs` (feature `vercel`,
`vercel_runtime` Axum `VercelLayer`, SSE streaming preserved)
serves the identical `router(state)` as local TCP `main.rs`.
`crates/raxor-server/api/main.rs` is the Vercel function entry.
Fluid compute streaming + in-function concurrency fit AG-UI SSE.

### Durable execution without Workflow SDK
Petri runs already checkpoint to `workflow_events` and reattach
by replay. Serverless slice rule: each invocation advances a
run by a bounded slice (time/turn budget), checkpoints
messages/events/run status to Postgres, and if unfinished
self-invokes continuation (`POST /internal/continue`, secret
header) or is resumed by the client's reattach. Cold start
must not reconcile other instances' runs — gated by
`RAXOR_SERVERLESS=1` in `build_state` (also skips local
handler-repo init; registries materialize from git pins to DB).

### Sandbox: agent outside, tools inside
Add a Vercel Sandbox REST backend behind the existing sandbox
executor trait: create/connect named sandbox per conversation
(name stored in DB), `runCommand` for bash, file APIs for
read/write/edit. Local workspace tools remain local-mode only.

### ACP serverless
Local stdio ACP agents cannot run in a function. Serverless
profiles are: direct-LLM (any OpenAI-compatible endpoint) and
remote ACP (`RAXOR_REMOTE_ACP_URL`, tunnel/websocket). Manual
local profiles stay local; Auto routing must treat profile
availability as deployment-scoped.

### State rules
Durable state only in Postgres. In-process maps (steer inbox,
cancel flags, ACP handles, caches) are best-effort per instance;
cross-instance signals (steer/cancel/approval) move to DB rows
polled at turn boundaries. RSI knowledge: definitions in git,
utility in DB (docs/RSI-COORDINATOR.md) — identical behaviour
local vs Vercel except measured data.

## Deploy

UI + function in one Vercel project (`vercel.json`):
static UI build, `api/main.rs` Rust function (maxDuration 300).
Env (host secrets, never committed): `DATABASE_URL`
(Supabase pooled Postgres), `RAXOR_SERVERLESS=1`,
`RAXOR_ADMIN_API_KEY`, `RAXOR_SERVER_PUBLIC_ORIGIN`,
LLM keys via profile `env:` refs, Vercel Sandbox token if
sandbox backend enabled.

## Phases

1. Done: serverless flag/gates, Vercel Rust entrypoint compiles,
   RSI knowledge split, UI static deploy config.
2. Done (code): bounded slice cap `RAXOR_RUN_SLICE_SECS`
   (default 240), `/internal/continue` secret endpoint,
   20-slice cap in run_signals, self-invoke helper, DB
   steer/cancel signals.
3. Done (code): Vercel Sandbox REST bash backend
   (`vercel_sandbox.rs`, env-gated), wired into bash tool.
4. Live deploy verification (owner secrets: Vercel + Supabase):
   connect Vercel, set DATABASE_URL/RAXOR_SERVERLESS=1/
   RAXOR_ADMIN_API_KEY/RAXOR_CONTINUE_SECRET/RAXOR_PUBLIC_URL,
   deploy, migrations run on startup, Playwright UI connect.
