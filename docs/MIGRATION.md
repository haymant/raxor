# Migration guidance: RIGA capabilities in RAXOR (Waves R0–R6)

RAXOR is the product; RIGA (`7f0bc6e`, read-only) was the donor
inventory. No RIGA crate is a dependency of RAXOR. Code that was
copied/adapted carries a provenance header in the RAXOR module and
is recorded in `docs/RIGA-INVENTORY.md`. This document is the
operator/user-facing parity and migration guide for the workflow
waves in `docs/WORKFLOW-ADR.md` (§10 R0–R6, §15.14–20).

## What runs where

- Ordinary conversations still run on ACP coding agents. The Petri
  diagram over a conversation remains a **projection**
  (observability only); it never drives execution.
- Executable workflows are separate durable objects: a published,
  immutable template revision pinned by each run, executed by the
  deterministic scheduler in `raxor-server` over the contracts in
  `raxor-workflow` / `raxor-execution` / `raxor-agent`.
- Deterministic handlers (`builtin.validate/map/join/copy_artifact`)
  run with no external agent and no RIGA. `raxor.agent_task`
  transitions invoke an ACP agent with a pinned profile revision and
  an explicit, bounded context package.
- Removing or replacing an ACP adapter does not invalidate published
  template revisions: definitions name handlers/profiles, and a run
  pins the revision + content hash. A handler/profile that no longer
  exists fails that transition explicitly; it does not silently
  rewrite the definition. Changing semantics requires publishing a
  new revision.

## Feature flag

Workflows are **on by default** since Wave R6 (the Pilot passed).
The flag remains as a kill switch:

- Unset, empty, `1`, `true`, `yes`, `on` → enabled.
- `RAXOR_WORKFLOWS=0` (or `false`/`no`/`off`) → disabled: every
  template/run endpoint returns 404 and the UI hides Run/Create
  workflow. The conversation projection is unaffected.
- `/health` reports the effective state.

## Configuration

| Env var | Default | Meaning |
|---|---|---|
| `RAXOR_WORKFLOWS` | on | `0/false/no/off` disables executable workflows |
| `RAXOR_RESOURCE_SAMPLE_INTERVAL_MS` | 2000 | Resource sampling interval, clamped 1000–5000 |
| `RAXOR_ADMISSION_MEMORY_BYTES` | measured host available | Operator-declared admission memory capacity |
| `RAXOR_ADMISSION_VRAM_BYTES` | unknown | Operator-declared VRAM capacity (no GPU sensor) |
| `RAXOR_ADMISSION_ALLOW_UNKNOWN` | false | Admit declared requests despite unknown telemetry |
| `RAXOR_LOCAL_MODEL_MARGIN_BYTES` | 1.5 GiB | Deprecated: GGUF preflight removed (docs/LLM-PROVIDERS.md); parsed but unused |

## Usage accounting (R3)

- Records are per request, idempotent by `usage_id`, with
  provider/model/API, input/output/cached tokens, budgets, reported
  cost, accounting source (`provider_reported` /
  `tokenizer_counted` / `estimated`) and completeness
  (`complete` / `partial` / `unknown`, re-derived server-side).
- **Delta vs snapshot:** delta records are summed; snapshot records
  (e.g. ACP `usage_update` context occupancy) contribute only the
  latest snapshot and a count. Snapshots are never summed, and
  context occupancy is never treated as input tokens.
- Missing measurements are `null` (unknown), never zero.
- Totals reconcile across task / provider run / workflow run /
  template / conversation, with an explicit unassigned remainder
  per dimension (`GET /api/v1/usage-records`, run snapshot `usage`).
- Historical ACP `usage_events` were backfilled as snapshots by
  migration `0014`.

## Timing and resource telemetry (R4)

- Durations are measured on a monotonic clock stamped with a
  process epoch. Cross-epoch (restart-spanning) elapsed time is
  unknown, never fabricated; wall timestamps are display metadata.
- Queue wait, execution, approval wait and retry delay are separate
  intervals. Rollups are overlap-aware: active execution is the
  union of intervals; total work (the sum) is labelled separately;
  critical path is estimated when dependencies are inferred from
  the template graph.
- Resource scopes are explicit: `server_process`,
  `child_pid_tree` (the local ACP subprocess tree; the only
  task-attributable scope), `host_system`, and GPU. Server/host
  numbers are environment measurements, not task consumption.
- Sampling: start + every 1–5 s + final; raw samples capped at
  300/task, then minute → hour → final rollups. Short tasks may
  only have start/end samples.
- Linux reads `/proc`; macOS reads `ps`/`vm_stat` (peak RSS unknown
  there). Remote agents have no local PID, so child metrics are
  unknown. **GPU/VRAM has no sensor and is always reported
  unknown, never zero.**
- Local-model GGUF preflight is **removed** (direct LLM executor):
  RAXOR embeds no GGUF/llama.cpp and fits no local models. Local
  models run in standalone OpenAI-compatible servers (oMLX,
  MLX-LM, Ollama, LM Studio) reached over HTTP by
  `executor_kind='llm'` profiles — see docs/LLM-PROVIDERS.md.
  `raxor-execution::local_model` is deprecated, unreferenced
  decision logic only.

## Admission (R5)

- Templates may declare per-transition `resources` (CPU class,
  memory/VRAM request+limit, provider/model, concurrency, priority,
  queue policy) and a `resource_policy` (hard limits, allowlists,
  known-telemetry requirement). Undeclared transitions keep the
  pre-R5 behavior exactly.
- Outcomes: `admit`, `queue`, `reject`, `require_user_decision` —
  explainable and persisted with all inputs (request, policy,
  capacity snapshot, estimator version/samples/confidence) in
  `admission_decisions` (migration `0016`) and the run snapshot.
- Hard limits and provider/model allowlist mismatches reject and
  cannot be overridden. Capacity/unknown/stale outcomes can be
  overridden with a recorded reason (create-time
  `admission_override_reason` or
  `POST /api/v1/workflow-runs/{id}/admission/{decision_id}/override`).
- The memory estimator needs ≥20 historical child-RSS samples and
  confidence ≥0.5 before filling a missing request; an estimate
  never raises a hard limit.
- Declared VRAM requests require a user decision by default,
  because VRAM capacity is unknown without
  `RAXOR_ADMISSION_VRAM_BYTES`.
- Admission is preflight/queue control over persisted leases, not
  OS-enforced cgroup limiting.

## Export / import (R6)

- `GET /api/v1/workflow-templates/{id}/export` →
  `raxor.workflow-template-export/v1`;
  `POST /api/v1/workflow-templates/import` publishes it as a new
  template (content hash verified).
- `GET /api/v1/workflow-runs/{id}/export` →
  `raxor.workflow-run-export/v1`: pinned definition plus tokens,
  executions, tasks, events, usage, timing, resources, admission
  decisions and anchors. Credential-shaped fields are redacted;
  `secret_ref` references are preserved.
- `POST /api/v1/workflow-runs/import` imports the run as a
  **read-only historical record** with remapped ids (provider
  run/session links dropped), or `mode: "template_only"` for just
  the template. No effect is replayed; a non-terminal export
  imports as cancelled history. Import is idempotent per export
  hash + owner.
- This is distinct from `raxor.petri-export/v1`, which exports the
  conversation **projection** for viewing (see
  `docs/WORKFLOW-PETRI-MAP.md`).

## Recovery guarantees

- Run state, events, tokens, tasks, usage, timing, resource and
  admission records are durable in SQLite/Postgres and survive
  restart. Restart reconciliation classifies stale claims
  (safely-retryable / queryable / waiting-for-user / unknown);
  unknown external effects park for explicit resolution, never
  blind replay.
- Approval/elicitation decisions resume the same attempt once;
  cancellation is durable and propagates to children.

## Parity summary vs RIGA

Copied/adapted (with attribution): usage record semantics and
cursor pagination, GGUF fit/context logic as preflight, agent
policy/dispatch semantics, executor contracts. Not imported: RIGA
provider/tool loop (ACP provides it), llama.cpp engine/download,
session/secure stores, RIGA UI/CLI/Tauri, and RIGA's zero elapsed
times (unknown stays unknown). See `docs/RIGA-INVENTORY.md` for the
per-module record.

## Honest limitations

- Real ACP agent smoke for workflow agent tasks is exercised via
  the fake ACP agent in tests; a live third-party agent run is an
  operator check (`docs/VERIFY.md`), not claimed here.
- macOS resource sampling is parser-tested; it was not executed on
  macOS during R4.
- No GPU/VRAM sensor; no OS-level resource enforcement.
