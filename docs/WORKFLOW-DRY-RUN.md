# Workflow dry runs (Wave B sandbox)

A dry run executes a workflow proposal or a template revision in
an isolated snapshot of the bound workspace, with side effects
gated by effect class, and records exactly what was pinned, what
executed, what was mocked/recorded, and what changed in the
sandbox. The original workspace is never mutated. Dry runs are
the execution half of autonomous-conversion equivalence checking:
the result record (`raxor.workflow-dry-run-result.v1`) is the
data Wave C autonomous conversion compares against the source
chat (`docs/WORKFLOW-AUTONOMOUS.md`): exact compare for
deterministic output, LLM-judge for agent output, mocked steps
labelled not proven and blocking autonomous publish.

A dry run is a normal workflow run with `mode = 'dry_run'`
(same scheduler, tokens, transition executions, events, SSE,
cancellation, chat projection), plus a `workflow_dry_runs` record
(migration 0021, SQLite + Postgres) holding the pinned input,
sandbox description, baseline manifest, diff, and result.

## Entry points

UI (workflow dialog):

- **Dry run beside Publish** in the Conversion panel — a
  validated proposal can be dry-run *before* publishing;
  publishing is never implied.
- **Dry run beside Run now** for a published proposal.
- **Dry run beside Run** in the editor toolbar — the selected
  template's published revision, or the current proposal in
  proposal mode. One click with defaults; required parameters
  open the parameter overlay (with the agent-task policy choice).
- Results land in the chat (workflow steps, mocked steps labelled
  `(dry-run mock)`) and in the inspector: Run details shows the
  dry-run panel (status, policy, sandbox, pinned-input hash,
  per-transition mock/recorded/approval flags, workspace diff,
  final output, timing/usage).

API (all under `/api/v1`, OpenAPI documented):

| Endpoint | Purpose |
|---|---|
| `POST /workflow-dry-runs` | Create from `proposal_id` **or** `template_id` (+ optional `template_revision_id`; default latest published). Body: `conversation_id`, `params`, `workspace_id`, `worktree_id`, `agent_task_policy` (`mock`\|`readonly`), `recorded_outputs`, `retain_sandbox`. `Idempotency-Key` supported (same key + same body replays; different body 409). |
| `POST /workflow-proposals/{id}/dry-run` | Dry-run a validated or published proposal. |
| `POST /workflow-templates/{id}/dry-run` | Dry-run a template revision. |
| `GET /workflow-dry-runs` | List; filters `conversation_id`, `proposal_id`, `template_id`, `workflow_run_id`. |
| `GET /workflow-dry-runs/{id}` | Full record: pinned input + hash, sandbox, per-transition views, mocked/approval-needed lists, final output, diff, result, failure, timing, usage. |
| `DELETE /workflow-dry-runs/{id}/sandbox` | Remove a retained sandbox (idempotent; 409 while running). |

The run snapshot (`GET /workflow-runs/{id}`) also carries `mode`
and an embedded `dry_run` object.

Proposal handling: a published proposal dry-runs its exact
published revision. A validated (unpublished) proposal is parsed
against the current handler registry, script handlers auto-pinned
exactly as publish would, and the definition materialized as a
*draft* revision under an archived hidden template
(`Dry run · <name>`, excluded from the template list). The
proposal itself is untouched and remains not executable. A
rejected proposal, or a template revision with unpinned script
handlers, fails visibly with 422 before anything is created.

## Pinned input

`pinned_input` (`raxor.workflow-dry-run-input.v1`) captures, and
`pinned_input_hash` is the SHA-256 of its canonical JSON
(excluding ids/timestamps, so re-capturing the same proposal over
the same workspace state reproduces the same hash):

- source: kind, proposal id/status/definition hash, template +
  revision id/number/status, executed definition hash,
  conversation id, proposal `source_hash`, full `source_scope`,
  `scope_kind`, source prompt hash, classifications;
- normalized parameters + `params_hash` (secret params stay
  `{"secret_ref": ...}` references, never plaintext);
- workspace identity: workspace/worktree ids, root path,
  snapshot kind, git HEAD/branch/dirty state/status entries/
  dirty-patch hash/untracked list, baseline file count/bytes;
- per-`agent_task` profile pins: profile id, revision resolved
  at capture time, executor kind, subagent profile, tool
  allowlist — the pinned revision wins over "latest at claim";
- per-transition handler pins + effect classification (exact
  script-handler pin, effect class, mutating/network/workspace
  permissions);
- `agent_task_policy`, recorded outputs, retain flag, and
  `admission: "skipped_in_dry_run"` (admission preflight is
  skipped so a dry run never parks; this is recorded, not
  silent).

Treat pinned input and recorded outputs as private conversation
content. Exports remain best-effort redacted, never proven clean.

## Sandbox snapshot

Sandboxes live under `<lake_dir>/dry-runs/<dry_run_id>/`.

- **Git workspace**: detached `git worktree add` at HEAD.
  Dirty state is included explicitly: the `git diff HEAD
  --binary` patch (capped at 64 MiB; over-cap fails visibly) is
  applied inside the sandbox only, and untracked files are
  copied in. **Ignored files are not copied** — this is recorded
  in the sandbox description. A workspace that is a repo
  subdirectory maps to the corresponding sandbox subdirectory.
  File mtimes are restored from the original so time-ordered
  builtins (e.g. `builtin.latest_file`) see the same ordering.
- **Snapshot caps** apply to git and non-git workspaces alike
  (tracked-tree size is preflighted via `git ls-tree` before any
  worktree is created; untracked copies count against the same
  caps): default 20,000 files / 512 MiB, overridable with
  `RAXOR_SNAPSHOT_MAX_FILES` / `RAXOR_SNAPSHOT_MAX_BYTES` and
  recorded in the sandbox description. Over-cap fails visibly.
- **Non-git workspace**: capped recursive copy (20,000 files /
  512 MiB; over-cap fails visibly). `.git` directories are
  excluded and recorded; symlinks are recreated only when their
  target resolves inside the source root — external symlinks and
  special files are skipped and recorded, never followed.
- **No workspace**: an empty sandbox for pure/mocked templates.
  If any builtin/script transition needs workspace read/write
  and no workspace/worktree is bound or passed, creation fails
  with 422 ("dry run needs a bound workspace…") and creates
  nothing.

A baseline manifest (kind/size/mtime/symlink target/SHA-256,
hashing capped at 256 MiB total with truncation flagged) is
captured before execution. After the run, the manifest diff is
the dry-run delta: added/modified/deleted lists (capped at 500
each, full counts + truncation flag). Git status/diff-stat
versus HEAD is also recorded, labelled as including pre-existing
dirty state.

Retention: by default the sandbox is removed after diff capture
(`git worktree remove --force` + `git worktree prune`, then the
directory). `retain_sandbox: true` keeps it for inspection;
retained sandboxes are swept after 7 days on the next dry-run
creation, and can be removed early via the DELETE endpoint.

**Honest limit**: script handlers are not OS-sandboxed. As in
live v1, a declared `network = false` is trusted; dry runs strip
declared env vars, set cwd/HOME inside the sandbox, and set
`RAXOR_DRY_RUN=1` / envelope `context.dry_run`, but a script
writing to an absolute path outside the sandbox still can, with
server-user permissions. The diff covers the sandbox workspace
subtree only.

## Side-effect gating

Decided per transition from the pinned handler classification
before dispatch; every output carries a `_dry_run` anchor
(`mocked`, `recorded`, `approval_needed`, `executed_in_sandbox`,
effect class, reason) that survives output mappings.

| Transition | Dry-run behaviour |
|---|---|
| Pure / local-idempotent non-network handler (incl. workspace-write script handlers) | Executes in the sandbox. Launching the dry run is the approval for sandbox writes, so the script approval gate is skipped; declared env vars are **not** copied in. |
| `external_non_idempotent` handler | Mocked/recorded — never executed. |
| Script handler declaring network | Mocked/recorded. |
| Unknown / missing pinned script spec | Classified conservatively (external + network + mutating) → mocked. |
| `builtin.copy_artifact` | Mocked (it writes an artifact DB row outside the sandbox). |
| `raxor.subagent_dispatch` | Always mocked. |
| `raxor.agent_task`, policy `mock` (default) | Always mocked/recorded; no agent dispatched. |
| `raxor.agent_task`, policy `readonly` | Direct-LLM profiles only: builtin tools restricted to `read`/`grep`/`glob`, MCP servers dropped entirely, tool root forced to the sandbox, mutating/shell/network/extra-dir approvals forced deny. ACP profiles are mocked with an explicit reason (an external agent's tools cannot be constrained to readonly). |

Mocked outputs are deterministic: recorded outputs from the
source chat win (proposal classifications' `source_refs` →
tool-call results in the source scope, replayed as
`{text, recorded_result, tool_name, tool_call_id}`), then
request-supplied `recorded_outputs` (per transition key; bare
values normalized to `{output, source}`). With neither, an
explicit placeholder (`[dry-run mock] transition … was not
executed …`) is used. Every mock is flagged
`approval_needed: true` — a live run performing that effect
needs the normal approval path. Nothing is ever silently
executed against a real external system.

## Result

`result` (`raxor.workflow-dry-run-result.v1`) plus top-level
fields on the dry-run record: status, per-transition
status/output/error/mock/recorded/approval flags, final output
(single end-place token payload, `{end_tokens: [...]}` for
several, else last completed output), workspace diff summary,
human-readable failure, timing, usage summary, pinned-input
hash, sandbox cleaned/retained flags. Events
`WorkflowDryRunCompleted` / `WorkflowDryRunFailed` are appended
to the run. Chat projection reuses workflow steps: user text
`Dry run workflow: …`, mocked steps labelled `(dry-run mock)`,
completion text naming the sandbox, mocked count, and that the
original workspace is untouched.

## Verification

- `cargo test -p raxor-server --test workflow_dry_run` —
  write handler in sandbox with dirty git workspace (original
  untouched, pinned-hash reproducibility), external + agent
  effects mocked/recorded (never executed, no provider runs),
  no-workspace 422, proposal recorded-output replay without
  publishing, readonly agent policy (LLM tools constrained to
  read/grep/glob, ACP mocked).
- Playwright `e2e/browser/workflow-dry-run.spec.ts` — proposal
  dry run beside Publish before publishing, toolbar Dry run
  beside Run after publish, inspector dry-run panel.
- Postgres migration 0021 is SQL-parity by construction; it has
  not been live-tested against a Postgres server.
