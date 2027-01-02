# Git handler registry + script handlers

Workflow transitions can run **script handlers** — Python,
TypeScript, or Bash programs versioned in a git repository —
alongside the builtin handlers and `raxor.agent_task`. A published
template revision pins the exact handler entry it runs
(registry + version + commit + source hash), so later registry
syncs never change what a published revision executes.

## Local registry (default)

On first start (workflows enabled) the server initializes a local
handler repo at `$RAXOR_LAKE_DIR/handlers-repo`:

- git repo on branch `main`, seeded once with `registry.toml` and
  example handlers (`com.example.text.word_count` python,
  `com.example.text.slugify` typescript,
  `com.example.text.line_count` bash — same content as
  `examples/handler-registry/`), initial commit with local git
  identity `raxor <raxor@localhost>` when unset;
- registered as the system-owned repo id `local`, **auto-confirmed
  / active** (it is ours; no pending review), visible to every
  owner like the seeded system template;
- idempotent: restarts never reseed or overwrite user edits. A
  fresh DB with an existing repo registers from its HEAD commit;
  user commits activate on restart. A non-empty non-git directory
  is never clobbered — the repo row reports `status: "error"` with
  the reason. Invalid handlers at HEAD report `error` and keep any
  previous current entries active.
- Drafts default here (`POST /handler-repos/drafts`, or
  `/handler-repos/local/drafts`). The local registry cannot be
  archived, and `confirm` does not apply to it (activation is via
  explicit commit/merge, below).

## Configured repos (fresh-lake sole execution)

`RAXOR_HANDLER_REPOS` (comma/newline/semicolon separated local
paths, `file://` URLs, or remote git URLs) auto-registers
handler repos as system-owned at startup and syncs local
changes on each restart — a fresh lake needs no manual copy or
UI step:

```bash
export RAXOR_HANDLER_REPOS=/path/to/handlers-repo,file:///path/to/other
# optional, explicit only: activate without pending review
export RAXOR_AUTO_CONFIRM_HANDLERS=1
raxor-server --proxy --port 8787
```

Without `RAXOR_AUTO_CONFIRM_HANDLERS=1`, discovery parks
`pending_review` exactly like a UI/API registration; with it,
confirm pins the commit and per-handler source hashes.
Local/`file://` clone+sync involve no network. The same pack
can be registered declaratively with
`raxor setup --handlers /path/to/repo` (also discovers the
pack's `workflows/`, `presets/`, `app/`; docs/DISTRIBUTION.md).

## Repo layout

```
registry.toml                      # optional discovery metadata
handlers/<namespace...>/<name>/
  handler.toml
  main.py | main.ts | main.sh      # entry, per language
  README.md                        # optional, shown in detail
  test_input.json / test_output.json  # optional fixtures
```

At least namespace + name (two segments under `handlers/`).
Segments are lowercase `[a-z0-9._-]` (a namespace segment may be
dotted, e.g. `com.example`). The handler key is the segments
joined with `.` and hyphens converted to underscores:
`handlers/com.example/files/latest-file` →
`com.example.files.latest_file` (namespace `com.example.files`,
name `latest-file`). Duplicate keys (including hyphen/underscore
collisions) fail discovery.

### handler.toml

```toml
version = "1.0.0"                  # required, handler-declared
schema_version = 1                 # default 1
language = "python"                # python | typescript | bash
entry = "main.py"                  # must match language
description = "Count words in text"
effect_class = "pure"              # pure | local_idempotent | external_non_idempotent
mutating = false
timeout_ms = 5000                  # optional, 100..=600000
max_output_bytes = 262144          # optional, 1024..=4194304
tags = ["text", "count"]
retryable_error_classes = ["script_error"]
input_schema = '''
{"type":"object","required":["text"],"properties":{"text":{"type":"string"}}}
'''
output_schema = '''
{"type":"object","required":["words"],"properties":{"words":{"type":"integer"}}}
'''

[permissions]
network = false
workspace = "none"                 # none | read | write
env = ["MY_FLAG"]                  # env names copied from server env
secret_env = ["RAXOR_KEY=env:RAXOR_PROXY_KEY"]  # secret refs, see below
```

Handler subprocess environment: cleared, then (a) the
non-secret endpoint allowlist when present in the server env
(`MEDIA_BASE_URL`, `RAXOR_MEDIA_BASE_URL`,
`RAXOR_PROXY_BASE_URL`, `UNSLOTH_BASE_URL`, `LLM_BASE_URL`),
(b) declared `permissions.env` names copied when present, and
(c) `permissions.secret_env` refs (`NAME` or
`NAME=env:SERVER_NAME`) resolved from the server environment at
execution only. Secret values are never stored in the registry,
logged, or returned: handler stdout/stderr is redacted for them,
and a missing ref fails closed naming the variable only. Dry
runs receive none of it. **Credential separation:** the upstream
(Unsloth) token and RAXOR admin/bootstrap credentials are denied
even if declared (`UNSLOTH_TOKEN`, `RAXOR_LLM_PROXY_KEY*`,
`RAXOR_ADMIN_API_KEY`, `RAXOR_API_KEYS`, `ACP_TUNNEL_TOKEN`) —
handlers that call the proxy get the RAXOR proxy key via an
explicit ref (e.g. `RAXOR_KEY=env:RAXOR_PROXY_KEY`, or
`UNSLOTH_API_KEY` set to the RAXOR key), never the Unsloth token.
Media handlers may declare `timeout_ms` up to the 600000
(600s) cap. A publish handler/transition receiving
`publish: false` is a no-op and never parks on the approval
gate; `publish: true` gates as usual.

Parsed by a TOML-subset parser (comments, sections, basic/literal
and multiline strings, integers, booleans, string arrays — no new
crates). Unknown fields/sections, bounds violations, entry/language
mismatch, oversized source (>512 KiB) or spec (>64 KiB), and
unsupported JSON-Schema keywords are all collected as discovery
errors; any error fails the sync visibly with **no partial
activation**.

Input/output schemas use a JSON-Schema subset: `type`, `required`,
`properties`, `additionalProperties`, `items`, `enum`, `const`,
`minimum`, `maximum`, `minLength`, `maxLength`, `minItems`,
`maxItems` (plus `title`/`description`/`default` annotations).
Anything else is rejected at discovery so a handler never relies
on unchecked constraints.

## Registry lifecycle (remote/cloned repos)

All endpoints are owner-scoped and workflow-flag gated
(`RAXOR_WORKFLOWS=0` → 404), like the rest of the workflow API.

| Endpoint | Effect |
|---|---|
| `GET /api/v1/workflow-handlers` | builtin specs + current script handlers |
| `GET /api/v1/handler-repos` | repos incl. git status fields |
| `POST /api/v1/handler-repos {name?, source, branch?}` | clone (local path or URL) to lake cache, discover+validate at candidate commit, park as `pending_review` with `pending_diff {added, changed[{handler_key,before,after}], removed, unchanged_count}`. **Never activates.** 201 (clone/discovery failure → repo with `status:"error"`, `last_error` set) |
| `POST /api/v1/handler-repos/{id}/sync` | fetch; candidate diff → `pending_review`, or `active` with no pending when identical. Current handlers never change until confirm |
| `POST /api/v1/handler-repos/{id}/confirm {commit_sha?}` | activate pending (must match), snapshot handler entries for that commit (history retained), checkout clone to the commit |
| `POST /api/v1/handler-repos/{id}/discard-pending` | back to `active`; a never-confirmed repo is archived (clone kept for inspection) |
| `DELETE /api/v1/handler-repos/{id}` | archive: handlers leave the current registry (new templates cannot pin them); **pinned entries are retained and pinned execution still runs** from the stored snapshot — archival is not a kill switch for published revisions |
| `GET /api/v1/handler-repos/{id}/handlers?search=&namespace=` | current handlers |
| `GET /api/v1/handler-repos/{id}/handlers/{key}` | detail incl. spec, readme, source (capped 64 KiB) |
| `POST /api/v1/handler-repos/{id}/drafts` | write a new handler into a draft git worktree/branch in the lake clone; no commit, no push. Returns `{branch, path, files, git_status}` |
| `POST /api/v1/handler-repos/drafts` | same, defaulting to the local registry (`repo_id` overrides) |

Discovery reads the candidate commit via `git ls-tree`/`git show`
— no checkout until confirm. Git safety: sources starting with
`-` and `ext::`/`fd::` transports are rejected (also disabled via
`-c protocol.*.allow=never`), branch names validated,
`GIT_TERMINAL_PROMPT=0`, clone/fetch timeouts, `--single-branch`.

Repo objects carry live git status: `remote_url`, `ahead`,
`behind`, `dirty`, `conflict`, `remote_empty`, `unrelated`,
`local`, `local_path`, plus `current_commit`, `pending_commit`,
`pending_diff`, `handler_count`, `last_sync_at`, `last_error`.

## Local ↔ remote merge strategy

The local repo is the working copy. Configuring a remote only adds
`origin` and fetches — never auto-push, never auto-pull-merge.
All state-changing actions are explicit:

| Endpoint | Effect |
|---|---|
| `POST /handler-repos/{id}/remote {url}` | set `origin`, fetch, return repo status (fetch failure recorded in `last_error`) |
| `POST /handler-repos/{id}/push {confirm:true}` | user-confirmed push only: empty remote or fast-forward ahead. Dirty tree or behind/diverged → 409. **Never force, never automatic** |
| `POST /handler-repos/{id}/commit {message}` | commit local working-tree changes (the dirty-state remedy; no stash). On the local registry this also activates handlers at the new commit |
| `POST /handler-repos/{id}/merge {strategy?}` | explicit merge of `origin/<branch>`: fast-forward when behind, merge commit when diverged, `--allow-unrelated-histories` when unrelated. Dirty → 409 |
| `POST /handler-repos/{id}/merge/resolve {resolutions:{path:"local"\|"remote"\|"both"}}` | resolve a conflicted merge, commit it, activate |
| `POST /handler-repos/{id}/merge/abort` | abort a conflicted merge cleanly |

Merge conflicts are detected **before the merge is committed**:
the same handler path changed on both sides (or present on both
sides of unrelated histories) with differing content, plus
non-handler files changed on both sides, are returned as
`409 {status:"conflict", conflicts:[{path, handler_key, kind,
local:{version,hash}, remote:{version,hash}}]}` — never a silent
overwrite. The merge stays in progress (status shows
`conflict:true`) until resolved or aborted. `"both"` keeps the
local handler at its path and lands the remote handler under a
`-remote` name suffix, so its key changes
(`...word_count` → `...word_count_remote`); non-handler files
take `local`/`remote` only.

A successful explicit merge (or local commit) **activates**
handlers at the merged commit and returns the handler diff — the
explicit merge + conflict resolution is the review, so there is
no second pending/confirm step for the local repo. If the merged
tree fails handler validation, the merge stands, previous current
entries stay active, and the response reports `activated:false`
with the error. Pinned handler commits/templates are unaffected
(entries retained).

## Template pinning

`TemplateTransition.handler_pin` is
`{registry_id, version, commit_sha, source_hash}` where
`source_hash = sha256(entry source || 0x00 || handler.toml)`, so
spec-only changes (permissions, schemas) also change the pin.
Absent on builtin transitions and pre-registry templates.

- **Auto-pin on save**: template create/revision/import and
  proposal publish fill a missing pin from the current registry.
  An explicit pin must match a *current* entry — a stale pin is
  rejected, never silently re-pinned. Ambiguous keys (same
  key+schema in two registries) require an explicit pin.
- Draft revision publish re-validates against current entries (a
  draft pinned to a superseded commit must be re-saved).
- **Run creation** validates pins against *all stored entries*
  (current + historical + archived): a published revision keeps
  running its exact pinned source after syncs, merges, archival.
- Execution resolves the pinned entry from the DB snapshot, never
  from a repo working tree.
- Dynamic expansion children naming a script handler are pinned
  from the current registry into the durable overlay (explicit
  child pins must match; ambiguity is rejected).
- Conversion prefers existing handlers: deterministic compile and
  LLM-draft validation match prompt/tool tokens against handler
  name/key/tags (score 2) and description (score 1); score ≥ 4
  with ≥2 distinct tokens and a unique best candidate replaces
  the agent task with the pinned script handler, classified from
  its effect/mutating declaration (review when
  mutating/external), with a provenance annotation. The builtin
  latest-file pattern still wins over script matching.

## Script execution

- **Input**: merged object — input-token fields < run params <
  transition args (args win) — validated against `input_schema`
  before running. Stdin envelope:
  `{input, args, params, inputs:{place:payload},
  context:{workflow_run_id, transition_key, attempt, handler_key,
  workspace_root?}}`.
- **Runners**: `python3 main.py`, `node main.ts` (Node native
  type stripping — **erasable syntax only**: no enums, namespaces,
  or parameter properties), `bash main.sh`. Source is materialized
  from the DB snapshot into a content-addressed lake cache
  (`handler-cache/<source_hash>/`), never executed from a repo
  working tree.
- **cwd**: the bound workspace root when `permissions.workspace`
  is `read`/`write` (the binding is the grant; no binding is a
  validation failure), otherwise an isolated temp dir.
- **Env**: cleared to `PATH`/`LANG`/`TZ` + spec-allowlisted names
  copied from the server env when present + `RAXOR_*` context
  vars. No secret plaintext is injected; proxy vars are stripped
  unless allowlisted.
- **Output**: stdout must be a single JSON value (non-objects wrap
  as `{value}`), validated against `output_schema`. The
  `_script_handler` anchor (handler key, registry, version,
  language, interpreter + version, commit, source hash, approval
  id) is preserved through output mappings like agent anchors.
- **Timeout/caps**: effective timeout is min(spec, transition),
  default 30 s, cap 10 min; the child is killed on timeout.
  Stdout/stderr caps default 256 KiB (spec up to 4 MiB); overflow
  kills the child (`output_too_large`). Stderr is truncated into
  `script_error` messages. Workflow cancellation is polled while
  the script runs and kills the child (`cancelled`).
- **Approval gate**: `mutating`, `workspace:"write"`, or
  `external_non_idempotent` handlers require a durable approval
  (capability `script_handler`, linked to run/task/execution)
  before execution; denial fails with `approval_denied`, an
  existing approved/pending approval for the execution is reused
  or resumed. Approval wait does not consume the script timeout.
- **Retries**: failure classes listed in
  `retryable_error_classes` retry per the transition retry spec.
- Error classes: `validation`, `handler_pin_mismatch`,
  `approval_denied`, `approval_timeout`, `script_error`,
  `script_timeout`, `script_output_invalid`, `output_too_large`,
  `cancelled`, `internal`.

### Sandbox limits (RSI R4, honest)

Script handlers spawn through the sandboxed executor
(docs/SANDBOX.md). With the default explicit
`RAXOR_SANDBOX_BACKEND=none` there is **no OS sandbox**: declared
`network`/`workspace` permissions are recorded and shown for
review but not OS-enforced, and a script runs as the server
user. With `RAXOR_SANDBOX_BACKEND=auto|sandbox-exec|bwrap` the
declared permissions become the enforced allowlist (workspace
`read` is read-only, `write` is read/write, network denied
unless `RAXOR_SANDBOX_NETWORK=declared|allow`), quotas and the
env allowlist apply, and an unavailable backend refuses
execution (`sandbox_unavailable`) instead of falling back.
Escape evidence for `sandbox-exec` is the L4 Mac gate
(docs/VERIFY.md R4) — not yet claimed. Either way: review
pending diffs (source is in the handler detail) before
confirming, and keep the approval gate, timeout, output caps,
and pinning to reviewed source.
