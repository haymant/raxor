# RAXOR

Protocol-driven, thin-client agent workspace. `raxor-server` (Rust/Axum) is the
authoritative backend and ACP client; it translates ACP events into AG-UI for
browser/Tauri clients. `@raxor.ai/react` is a headless React package on
`@ag-ui/client` following CopilotKit UI conventions (no CopilotKit dependency).

See `docs/ADR.md`, `docs/DECISIONS.md`, `docs/PROGRESS.md`.

## Quick start (local)

```bash
export PATH="$HOME/.cargo/bin:$PATH"   # if Rust is rustup-managed
cargo build -p raxor-server -p raxor-fake-agent   # fake agent sits beside server binary
cargo run -p raxor-server              # reads DATABASE_URL / RAXOR_LAKE_DIR (relative ok)
npx pnpm@12.30.1 install && npx pnpm@12.30.1 dev:ui
```

License: MIT OR Apache-2.0.
