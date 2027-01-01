# RAXOR

Protocol-driven, thin-client agent workspace. `raxor-server` (Rust/Axum) is the
authoritative backend and ACP client; it translates ACP events into AG-UI for
browser/Tauri clients. `@raxor.ai/react` is a headless React package on
`@ag-ui/client` following CopilotKit UI conventions (no CopilotKit dependency).

See `docs/ADR.md`, `docs/DECISIONS.md`, `docs/PROGRESS.md`.
Coding agents: read `AGENTS.md` first. Evidence-based RSI
(coordinator, stall detection, learning from episodes) is central
architecture — see `docs/RSI-COORDINATOR.md`.
To verify features by hand with the fake agent, see `docs/VERIFY.md`.

## Quick start (local)

```bash
export PATH="$HOME/.cargo/bin:$PATH"   # if Rust is rustup-managed
cargo build -p raxor-server -p raxor-fake-agent   # fake agent sits beside server binary
cargo run -p raxor-server              # reads DATABASE_URL / RAXOR_LAKE_DIR (relative ok)
npx pnpm@12.30.1 install && npx pnpm@12.30.1 dev:ui
```

## Agent profiles

Seeded ACP agents: fake (deterministic), GitHub Copilot CLI
(`copilot --acp --stdio`), and OpenCode (`opencode acp`, stdio
nd-JSON). In the ACP service dialog use **Add Copilot profile** /
**Add OpenCode profile** (or pick the agent in Profile / agent) to
create+select a profile; workspace binding sets the session cwd for
both. OpenCode prerequisite on the server host: OpenCode CLI on
PATH and `opencode auth login` done once in a terminal (it reuses
those provider credentials; if a GUI-launched server can't find it,
the profile command must be the absolute `which opencode` path).
If a Mode/Model pill says "not exposed", Session activity →
"ACP shape diagnostics" shows the sanitized mode/config shape the
agent actually sent.

## Proxy gateway (ACP + local models, one tunnel)

`raxor-server --proxy --copilot --opencode --port 8787` exposes
ACP agents at `/acp/v1/<agent>` and a local OpenAI-compatible
model server (default Unsloth `http://127.0.0.1:8888` —
requires its Bearer token even on localhost; pass it with
`--llm-key env:UNSLOTH_TOKEN`, override `--llm-url URL`,
extra servers `--llm name=url --llm-key name=env:VAR`) at `/v1/*`
(chat/embeddings/audio/images/models), behind the RAXOR API
key (`run` scope). One ngrok tunnel then serves both to a
remote RAXOR. See `docs/ACP-PROXY.md`.

License: MIT OR Apache-2.0.
