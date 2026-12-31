# MCP Apps host adaptor (thin, generic)

Status: v1 local, VM-verified with raxor-nip-app fixture; owner-Mac
evidence outstanding. No app-specific (NIP or other) code in RAXOR.

## Why thin

Data-centric dashboards (sources/claims/entities/…) belong to the
app that owns the domain, released independently (e.g.
`raxor-nip-handlers/app`, Rust stdio MCP binary). RAXOR only hosts:
one generic docked card + one generic server module. New apps need
config, not RAXOR code. MCP Apps is the stable extension
`io.modelcontextprotocol/ui` (spec 2026-01-26): a tool declares
`_meta.ui.resourceUri`, host renders the `ui://` HTML resource
(`text/html;profile=mcp-app`) in a sandboxed iframe, view calls
back with ordinary `tools/call` JSON-RPC over postMessage.

## Config (server env, operator-owned)

```bash
RAXOR_MCP_APPS_JSON='[{"id":"nip","name":"NIP Data",
  "command":"/path/to/raxor-nip-app","args":["--stdio","--fixture"],
  "env":{"NIP_APP_DATA":"/path/nip-data.json",
         "UNSLOTH_BASE_URL":"http://127.0.0.1:8888"}}]'
```

No config = empty app list, card shows honest empty state.
Env values are operator config; secrets stay in server env /
Secure Vault, never in the iframe.

## Server (`crates/raxor-server/src/mcp_apps.rs`)

- `GET /api/v1/mcp-apps` — configured apps (id/name only).
- `GET /api/v1/mcp-apps/{id}/ui` — spawn stdio server, MCP
  `initialize` → `tools/list` (find `_meta.ui.resourceUri`) →
  `resources/read`, return `{uri,mime,html,tools}`.
- `POST /api/v1/mcp-apps/{id}/tools/call` `{name,arguments,approved}`
  — spawn, initialize, `tools/call`, return structured result.
- v1 spawns per call (10s timeout, kill on drop): stateless,
  crash-isolated, app state lives in the app (its data file/API).
  Pooling/long-lived process is a later optimisation, not semantics.
- Honest errors: unknown app 404, binary missing/down/timeout 502
  with reason, tool error surfaced. Never fake success.
- Approval gate: mutating tools (annotation `readOnlyHint=false`,
  or name prefix review_/resolve_/write_/create_/update_/delete_/
  set_/publish_) require `approved:true`, else 403
  `approval_required`. Read tools (list_/get_/status/search_) auto.
  UI asks the user (confirm) before sending approved mutating calls.
  Normal API auth/scope middleware applies to all routes.

## UI (`packages/raxor-ui/src/mcpApp.tsx`, one card)

- Cards menu → Library → "MCP App" docked card (right default).
- App selector, reload, status/error banner.
- Iframe `sandbox="allow-scripts"` (no same-origin, no forms, no
  popups), `srcdoc` = app HTML with injected CSP meta
  (`default-src 'none'; script-src 'unsafe-inline'; style-src
  'unsafe-inline'; img-src data:; connect-src 'none'`) — view can
  only talk to host via postMessage bridge.
- Bridge: parent verifies `event.source` is the iframe, method
  `tools/call`, confirm-if-mutating, POSTs REST, replies
  `{jsonrpc,id,result:{structuredContent,content}}` or error.
## Theme bridge (dark/light consistent UX)

- Host theme = `documentElement[data-theme]` (`--rx-*` tokens,
  styles.css). Initial iframe paint: host injects `data-theme` on
  app `<html>` + `--rx-*` var snapshot + `color-scheme` into srcdoc.
- Live toggle: host MutationObserver posts
  `{type:"raxor:theme",theme:"dark"|"light",vars:{"--rx-bg":…}}`
  to iframe; app applies without reload. Vars are sanitised
  (`--rx-*` names, no markup) both sides.
- App contract: use `var(--rx-bg)` etc with own fallbacks,
  `:root[data-theme="dark"]` overrides, `prefers-color-scheme`
  fallback standalone. Reference: raxor-nip-app dashboard.
- Text fallback: if no UI resource / app down, banner + tool list
  names; chat/tool use unaffected.

## Security notes / limits v1

- Operator configures command = operator trust (same as ACP stdio
  profiles); app process runs with server user privileges — sandbox
  integration is future work, do not configure untrusted binaries.
- Iframe cannot read parent DOM/storage/token; bridge only exposes
  that app's tools. Origin check is source-window identity (srcdoc
  opaque origin).
- Not proven: owner Mac, Tauri shell, multi-app concurrency,
  entrypoints/view-state (draft spec), remote HTTP MCP apps,
  auth hardening beyond local operator config.

## Registry CRUD + git discovery

Persisted in `$RAXOR_LAKE_DIR/mcp-apps.json` (env
`RAXOR_MCP_APPS_JSON` apps stay active/read-only and merge in).
Manual `POST /api/v1/mcp-apps` and discovery both park
`pending_review`; `POST /{id}/confirm` activates (operator command
= server privileges, confirm is the trust gate). `PATCH /{id}`
edit/disable/enable (command edit re-parks pending), `DELETE /{id}`.
Only `active` apps serve UI/tools.

Discovery `POST /api/v1/mcp-apps/discover {path}` (local git repo)
scans `apps/<id>/app.toml`, `app/app.toml`, `mcp-apps.toml`:

```toml
id = "nip"
name = "NIP Data"
command = "{repo}/app/target/debug/raxor-nip-app"
args = ["--stdio", "--fixture"]
[env]
UNSLOTH_BASE_URL = "http://127.0.0.1:9"
```

`{repo}` expands to the repo path; discovery pins git HEAD commit +
sha256 of app.toml (`source_hash`), like the handler registry.
