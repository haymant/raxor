# RSI R6 — service workflows

Status: **VM-green / awaiting L4** (docs/TEST-PROFILE.md).
Long-running service instances from a workflow template or a
script handler: lifecycle, health, logs, ports, artifact
preview. Gate from RSI-VISION R6: lifecycle e2e + resource
quotas enforced — quotas are **partial** (below), and green
needs L4 Mac port/process evidence (VERIFY.md R6 section).

## What a service is

A service instance is a supervised child process, not a
workflow run. It is created from exactly one source:

- **handler**: `{kind: "handler", handler_key, repo_id?,
  commit_sha?}` — a pinned script-handler registry entry
  (current entry, or the exact pinned commit). Ambiguity
  across registries is a 400 asking for `repo_id`.
- **template**: `{kind: "template", template_id, revision_id?,
  transition_key?}` — a *published* template revision; the
  service process is one script-handler transition of that
  revision (auto-selected when there is exactly one, else
  `transition_key` is required). Builtin/agent transitions
  have no long-running process and are refused.

There is deliberately **no arbitrary-command source**: what
runs is always a reviewed, pinned handler snapshot. The spec
+ source text are snapshotted into the instance row at create
time, so a registry sync cannot silently change what a
restart runs. Materialisation is content-addressed under
`lake/handler-cache/<source_hash>/`, same as script handlers.

The child receives the handler envelope on stdin once
(`{input/params, args, context:{service_instance_id, port,
host, artifact_dir, workspace_root}}`) and environment:
`PORT`/`RAXOR_SERVICE_PORT`, `HOST`/`RAXOR_SERVICE_HOST`
(always `127.0.0.1`), `RAXOR_SERVICE_ID/NAME`,
`RAXOR_ARTIFACT_DIR` (`lake/services/<id>/artifacts`),
`RAXOR_HANDLER_KEY`, `RAXOR_SERVICE_PARAMS_JSON`, plus the
handler's declared `permissions.env` copied from the server
environment. It is expected to bind `127.0.0.1:$PORT` and
serve until stopped.

## Lifecycle (durable state machine)

```
created ──start──▶ starting ──healthy──▶ running ──stop──▶ stopping ──▶ stopped
   │                  │  ▲                   │                            │
   │                  │  └── auto-restart ───┤ crash                    │ start
   └──delete──▶ removed  └──────▶ failed ◀───┘                            ▼
                              stopped/failed ──start/restart──▶ starting
```

- Status, health, port, pid, restart counters, and generation
  live in `service_instances`; every transition appends a
  `service_events` audit row. Invalid transitions are 409
  with the allowed actions, never silent no-ops.
- **Stop** is SIGTERM to the child's process group, a grace
  period (`stop_grace_ms`, default 3000), then SIGKILL.
- **Restart** stops (if live) and starts again on the same
  allocated port; `restart_count` increments.
- **Restart policy** `never|on_failure|always` with
  `max_restarts` and exponential backoff (250ms→5s) applies
  to crashes and startup-health timeouts.
- **Server restart**: children are not adopted. Instances
  last seen `starting|running|stopping` reconcile to
  `failed` with `last_error = "server restarted; service
  child not adopted"` and an audit event. An orphan may
  still hold the port; the next start's conflict probe then
  reports `port_conflict` honestly instead of double-binding.
- **Delete** requires a non-live status, frees the port
  allocation, and keeps the row/logs/events for provenance.
- Non-GET service endpoints need the **approve** scope
  (creating/starting a listening process is a grant decision,
  like packages).

## Ports

- Requested port must be 1024–65535; `0`/null auto-allocates
  from `RAXOR_SERVICE_PORT_RANGE` (default `18100-18299`).
- Allocation is unique among non-deleted instances (partial
  unique index, SQLite + Postgres) and probe-checked against
  `127.0.0.1` at create and at every start. Conflicts are
  `409 port_conflict: …` naming the port. The probe is
  bind-then-release, so a race with an external process is
  possible; it surfaces as a failed start with the child's
  own bind error in its logs.
- The port is held across stop/restart (stable URL) and
  freed on delete. `GET /services/{id}/ports` reports the
  allocation and a live listening probe.

## Health checks

`health: {type: http|tcp|none, path, interval_ms, timeout_ms,
startup_grace_ms, failure_threshold, expect_status}`.
Defaults: HTTP `GET /healthz` every 1s, 30s startup grace,
unhealthy after 3 consecutive failures, status 200–399 ok.

- `starting → running` on the first healthy probe (or
  immediately for `type: none`). No healthy probe within
  `startup_grace_ms` kills the child and fails the instance
  (`last_error` names the startup health check).
- While running, health is a separate axis: an
  unhealthy-but-alive service stays `running` with
  `health_status: unhealthy` and `degraded: true` in the API
  — it is shown degraded, not silently failed.
- `GET /services/{id}/health` returns stored health plus a
  live probe when running/starting.

## Logs (bounded)

stdout/stderr/system lines are captured into `service_logs`
with per-instance sequence numbers. Retention is bounded:
only the newest **500 lines** are kept (pruned during
capture), each line truncated at 4096 chars. `GET
/services/{id}/logs?tail=&after_seq=` pages forward with
`next_seq`. Logs survive stop/restart/delete (provenance).

## Artifact preview (local-only)

The service writes artifacts under `RAXOR_ARTIFACT_DIR`.

- `GET /services/{id}/artifacts` lists files (bounded 500,
  symlinks never listed).
- `GET /services/{id}/preview/{path}` serves one file
  (directory → its `index.html`), and `/preview/` is the
  index. Safety: authenticated **and** loopback peer when
  connection info is present (real server; in-process test
  callers have no peer), percent-decoded segment checks
  (`..`, `/`, `\`, NUL refused), canonical-path containment
  so symlink escapes are refused, 10 MiB cap, content-type
  allowlist (unknown types are `application/octet-stream`
  attachments, never sniffed), `X-Content-Type-Options:
  nosniff`, CSP `sandbox`, `Cache-Control: no-store`.
- The service's own `http://127.0.0.1:<port>/` URL is shown
  in the API/UI alongside the preview path.

## Quotas via the R4 sandbox policy (partial)

Execution goes through the R4 sandboxed executor
(`ExecutionKind::Service`, docs/SANDBOX.md):

- Filesystem allowlist: read/write service home + artifact
  dir (+ workspace when the handler declares `workspace:
  write` and a `workspace_id` is bound; read-only for
  `read`), read-only handler cache. Env allowlist as above.
- Rlimit quotas (cpu seconds — cumulative CPU time, so raise
  `RAXOR_SANDBOX_CPU_SECS` for a busy long-running service —
  memory, file size, process count, open files) apply **when
  a sandboxed backend is
  configured** (`auto|sandbox-exec|bwrap`). Under the
  explicit `none` backend nothing is OS-enforced — the same
  honest limit as script handlers, and the instance view
  carries the quota values + this note.
- **Partial by design**: the R4 wall-time and output-byte
  quotas do not kill a long-running service (that would make
  "long-running" a lie). Output is bounded by log retention
  instead, and an optional per-instance `max_lifetime_ms`
  caps total runtime (a stop, not a crash; no auto-restart).
- A service listens by definition, so it declares network.
  A sandboxed policy that denies network
  (`RAXOR_SANDBOX_NETWORK=deny`, the sandboxed default)
  refuses the start fail-closed with
  `service_network_denied: …` — set
  `RAXOR_SANDBOX_NETWORK=declared|allow` to run sandboxed
  services. Enforcement evidence still inherits the R4 L4
  escape gate.
- Package-installed handlers keep the R5 grant ceiling: the
  package must still be installed and the granted subset
  must cover the handler's capabilities plus `network`, at
  create **and** at every start (`package_grant_denied`).

## API

```
POST   /api/v1/services                      create (auto_start?)
GET    /api/v1/services                      list + port range
GET    /api/v1/services/{id}                 instance view
DELETE /api/v1/services/{id}                 delete (non-live only)
POST   /api/v1/services/{id}/start|stop|restart
GET    /api/v1/services/{id}/logs?tail=&after_seq=
GET    /api/v1/services/{id}/health          stored + live probe
GET    /api/v1/services/{id}/ports           allocation + probe
GET    /api/v1/services/{id}/events          lifecycle audit
GET    /api/v1/services/{id}/artifacts       artifact listing
GET    /api/v1/services/{id}/preview/{path}  local-only preview
```

`auto_start: true` creates then starts; if the start is
refused (e.g. a port race), the error is returned and the
created instance remains listed for a manual start.
OpenAPI: `/api/v1/openapi.json` (create body documented).
UI: **Services** dialog (header Server icon / ⌘K → Services…)
— create form (handler or template source), instance list
with status/health/port/pid/restarts, start/stop/restart/
delete per allowed actions, bounded logs, artifact preview
in a sandboxed iframe. Polls every 2s while open.

## Migrations

`0025_rsi_r6_services` (SQLite + Postgres parity by
construction; Postgres not live-tested, L6):
`service_instances`, `service_events`, `service_logs`, with
the partial unique port index.

## VM evidence / gaps

VM-verifiable (done): pure state-machine/health/port/preview
unit tests (`services::tests`), API acceptance
(`crates/raxor-server/tests/service_r6.rs`: handler +
template sources, lifecycle, port conflicts, health
timeout, crash restart policy, bounded logs, preview
traversal refusal, reconciliation), JS panel tests
(`services.test.ts`), Playwright fake-service lifecycle
(`e2e/browser/services-r6.spec.ts`).

Not proven on the VM: macOS process-group/port behaviour
under Tauri and `sandbox-exec` service enforcement (L4),
Postgres live migrations (L6), real-workspace service UX
(L5/L7). Quota enforcement under a sandboxed backend is
construction + R4 evidence, not a service-specific escape
test. See VERIFY.md R6 for the L4 paste-back script.
