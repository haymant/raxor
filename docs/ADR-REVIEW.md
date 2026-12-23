# RAXOR ADR review — clarifications needed before execution

Date: 2026-12-24 (Asia/Singapore)
Source: `raxor_architecture_decision_record_and_muse_agent_handoff.md`
Repo checked: `haymant/raxor` exists, public, default branch `main`, **empty** (GitHub returns 409 “Git Repository is empty” for commits/refs). No local `~/workspace/raxor` checkout yet.
Local toolchain checked: Rust/cargo 1.100.0 via `~/.cargo/bin`, Node v24.22.1, npm 10.9.4, SQLite 3.45.1; `pnpm` and `psql` are not installed on this VM (pnpm can be pinned via `packageManager`/CI; Postgres tests belong in CI or a container).

## Verdict

The direction is sound: `raxor-server` as ACP client + AG-UI bridge, thin UI, durable identities, Petri projection from day one, SQLite local / Postgres hosted, auth always on.

It is **not yet executable as one prompt**. “First releasable” currently bundles at least five products: (1) ACP client in 3 transports, (2) AG-UI/REST server with auth/replay/approvals, (3) Petri workflow kernel with leases/effects in two runtime worlds, (4) React embeddable UI + CLI, (5) Tauri macOS + npm/crates.io/Vercel publishing. Executing that as one autonomous build is exactly the shape that jammed on 2026-12-03 (broad build, no slice passing tests, stopped by LI). It needs wave gates with passing tests per wave.

Below: the workspace question answered concretely, then every other unclear point I found, each with a recommended default. If LI approves the defaults as a bundle, execution can start at Wave 0/1 without further questions.

---

## 1. Workspace schema — answer to the quoted question

**Recommendation: reusable registered workspaces, not 1:1 with a conversation — with a per-conversation worktree instance for mutating coding work.**

Reasoning: §8 says “a conversation has one absolute workspace root by default; additional directories require explicit authorization” and `Conversation.workspaceId` is singular. That reads as: many conversations may point at the same repo root (normal: several threads about one repo), each conversation has exactly one primary root at a time. The isolation unit for concurrent mutation is the **worktree**, not the workspace registration.

### What is wrong with the quoted proposal

1. `workspaces.conversation_id` duplicates `conversations.workspace_id` in the opposite direction — two sources of truth that will disagree. Pick one direction: `conversations.primary_workspace_id -> workspaces.id`.
2. `workspace_grants` duplicates §10’s `capability_grants` (session-scoped Always Allow, policy revision, expiry, revocation). Two grant tables = two revocation paths = a security bug waiting. Extend `capability_grants`; do not add `workspace_grants`.
3. `kind='remote'` with a local `root_path` is meaningless: a root path only exists on a specific host. A hosted/Vercel server cannot canonicalize or symlink-check a path on LI’s Mac. Workspaces need a `host_id`, and containment enforcement for remote roots must happen on that host (agent/host daemon), not in the hosted server.
4. `git_branch` on the workspace conflates registration with a worktree instance. Branch/base-commit/worktree-path have their own lifecycle (create, archive, remove) and belong in a separate table.
5. `policy_json` is undefined and overlaps `ScenarioProfile.approvalPolicyId` (which itself points at a policy entity the ADR never defines). Precedence workspace-policy vs profile-policy vs capability grant must be stated.
6. No uniqueness: the same canonical root can be registered twice, splitting grants/approvals across two IDs. macOS case-insensitive paths make this worse.
7. `Run` does not snapshot workspace/worktree. If a conversation is rebound to another root, historical runs/approvals would silently point at the new root. Runs and approvals must carry immutable `workspace_id`/`worktree_id`.
8. §8 “dedicated Git worktree **under the authorized root**” pollutes the repo and risks the agent committing its own worktree. Conventional placement is a sibling directory or under `RAXOR_LAKE_DIR/worktrees/<workspace_id>/<worktree_id>`, still authorized and containment-checked.

### Corrected baseline

```sql
CREATE TABLE execution_hosts (
  id            TEXT PRIMARY KEY,
  kind          TEXT NOT NULL,            -- 'local' | 'remote' | 'hosted'
  name          TEXT NOT NULL,
  platform      TEXT,                     -- 'macos' | 'linux' | 'windows'
  endpoint_ref  TEXT,                     -- env/config key name, never a secret value
  status        TEXT NOT NULL DEFAULT 'active',
  created_at    TEXT NOT NULL,
  updated_at    TEXT NOT NULL
);

CREATE TABLE workspaces (
  id                  TEXT PRIMARY KEY,
  host_id             TEXT NOT NULL REFERENCES execution_hosts(id),
  name                TEXT NOT NULL,
  root_path           TEXT NOT NULL,      -- canonicalized absolute path ON host_id
  vcs_kind            TEXT NOT NULL DEFAULT 'none',  -- 'none' | 'git'
  status              TEXT NOT NULL DEFAULT 'active', -- 'active' | 'archived' | 'invalid'
  policy_version      INTEGER NOT NULL DEFAULT 1,
  policy_json         TEXT NOT NULL DEFAULT '{}',    -- versioned schema, see below
  created_at          TEXT NOT NULL,
  updated_at          TEXT NOT NULL,
  archived_at         TEXT,
  UNIQUE (host_id, root_path)
);

CREATE TABLE workspace_worktrees (
  id              TEXT PRIMARY KEY,
  workspace_id    TEXT NOT NULL REFERENCES workspaces(id) ON DELETE RESTRICT,
  conversation_id TEXT,                   -- owning conversation, if dedicated
  root_path       TEXT NOT NULL,          -- canonicalized; default under RAXOR_LAKE_DIR/worktrees/...
  branch          TEXT NOT NULL,
  base_ref        TEXT NOT NULL,
  base_commit     TEXT,
  status          TEXT NOT NULL DEFAULT 'active', -- 'active'|'archived'|'removed'|'invalid'
  created_at      TEXT NOT NULL,
  updated_at      TEXT NOT NULL,
  removed_at      TEXT
);

-- conversations: add primary_workspace_id TEXT REFERENCES workspaces(id),
--              primary_worktree_id  TEXT REFERENCES workspace_worktrees(id)
-- runs:        add workspace_id, worktree_id  (immutable snapshot at run start)
-- approvals:   add worktree_id (workspace_id already in ADR)
-- capability_grants: extend, do not duplicate:
--   id, session_id, conversation_id, workspace_id, worktree_id,
--   capability, target_pattern, target_path,  -- canonicalized when path-scoped
--   policy_revision, expires_at, revoked_at, revoked_reason,
--   created_at, created_by
```

`policy_json` v1 shape (validated at the boundary, unknown fields rejected):

```json
{
  "version": 1,
  "access": "read_write",
  "symlinkEscape": "deny",
  "allowShell": "approval",
  "allowNetwork": "approval",
  "additionalRoots": []
}
```

Invariants: canonicalize on write **on the host that owns the path**; reject `..`/symlink escape at every file/Git/shell operation, not only at registration; archived/invalid workspace cannot start new runs but historical runs stay readable; deleting a workspace with runs/approvals is RESTRICT (archive only); additional directories are `capability_grants` with `capability='fs.extra_dir'`, never a second table.

**Honesty constraint:** containment is only enforceable against operations RAXOR itself performs (fs/terminal client capabilities, its own Git/file tools) and against permission requests the agent chooses to send. A local ACP agent subprocess (e.g. Copilot CLI) runs with the user’s OS privileges; RAXOR cannot sandbox it by schema alone. Real isolation needs an OS sandbox/container/worktree + agent cooperation. The ADR should say this instead of implying the DB enforces it.

---

## 2. Other unclear points, with recommended defaults

### A. Scope and slicing (blocking)
- **Unclear:** one “first release” containing everything in §18, no per-slice acceptance.
- **Default:** waves with gates (below). Each wave ends green (fmt/clippy/tests), committed, and reported with exact counts. No wave starts until the previous gate passes. Publishing/Vercel/Tauri-signing are last, not parallel.

### B. Missing input documents (blocking for UI fidelity)
- **Unclear:** ADR reconciles `raxor-ui-handoff-spec.md`, a Copilot review, a secondary discussion, and “RIGA conventions” — none are in the empty repo or attached. UI layout, component inventory, and RIGA tool conventions cannot be reproduced from the ADR alone.
- **Default:** LI either attaches those inputs, or accepts a functional-but-invented UI (chat, approvals, workflow projection, artifacts) in Wave 3 and iterates visually after.

### C. Tenancy / principal identity (blocking for schema)
- **Unclear:** API keys exist, but no `owner_id`/principal on conversations, workspaces, profiles, artifacts. Hosted multi-user? Or single-user with multiple keys/scopes?
- **Default:** single-tenant first release; every record carries `created_by_key_id` for audit, and an `owner_id` column defaulting to a single local principal so multi-tenancy is a migration, not a redesign. Scopes enum: `read`, `run`, `approve`, `admin`.

### D. Which ACP agent first, and agent registry (blocking for Wave 2/3)
- **Unclear:** `agentId` appears everywhere; no agents table, no spawn command/env/cwd config, no `mcpServers` policy. Copilot CLI ACP is public preview, stdio or TCP (`copilot --acp --stdio` / `--port`), per GitHub Docs — not WebSocket/Streamable HTTP.
- **Default:** `agents` table (id, name, transport, command/args or endpoint_ref, env_refs, enabled). First real agent: Copilot CLI over stdio. Deterministic fake ACP agent for CI from day one. Client capabilities: advertise `fs` read/write + terminal only if RAXOR services them with containment + approval; otherwise advertise none and rely on agent permission requests. Decide explicitly — this changes the security story.

### E. Remote ACP transports (likely defer)
- **Unclear:** Streamable HTTP + WebSocket ACP are RFD/preview, not stable v1; the Dev Tunnel `wss://…` endpoint implies some remote ACP server exists — what runs there, and who operates it? Token/endpoint are not provided (and must not be pasted in chat).
- **Default:** one internal ACP client interface; ship `stdio` first, `remote-ws`/`remote-http` behind the same interface with fake-server conformance tests; live tunnel test stays gated on LI configuring `ACP_TUNNEL_TOKEN`/endpoint in CI secrets. Do not claim remote compatibility from the `acp-ui.github.io` reachability check (ADR already says this — keep it).

### F. AG-UI resume/replay semantics (blocking for bridge)
- **Unclear:** AG-UI 1.0 HTTP/SSE binding has no stream resumption (`Last-Event-ID` unused; re-running is a new `runId`). ADR adds cursor replay + idempotent `POST /ag-ui` on `runId` + `resume` for approvals. Same-`runId` POST with new messages: attach-only, or continue? Approval decision via REST vs AG-UI resume — which is authoritative? What if both race?
- **Default:** RAXOR extension, documented as such: same `runId` + cursor = attach/replay only, never new prompt; new prompt = new `runId`; approval decision is authoritative via REST (idempotent), AG-UI `resume` is a wake-up hint that re-reads durable state. Event cursor stays opaque `(sequence, epoch)`.

### G. Messages/state persistence (missing tables)
- **Unclear:** no `messages` table, no run state-snapshot storage, `messages: unknown[]`. Reconnect/snapshot (§5) needs durable message + state records, plus prompt-retention/privacy policy.
- **Default:** `messages(id, conversation_id, run_id, role, content_json, sequence, created_at)`, `run_snapshots(run_id, revision, state_json, updated_at)`. Store prompts locally by default; hosted retention configurable; never log prompt secrets (already in ADR).

### H. Profiles and approval policies (dangling references)
- **Unclear:** `approvalPolicyId` has no entity; `workflowTemplateId` has no template table; `layout` inside a runtime profile mixes UI prefs with execution config; model parameters beyond `modelId` undefined.
- **Default:** `approval_policies(id, revision, rules_json)` versioned like profiles; workflow templates deferred (nullable FK, no table until Wave 4); move `layout` to UI preferences, keep profile = agent/model/instructions/tools/policy/workspace-policy.

### I. Petri: projection vs execution (conceptual, blocking for Wave 4)
- **Unclear:** if the ACP agent is a black box executing its own tools, the workflow kernel cannot “execute” its transitions, and a stateless hosted handler cannot step inside a live ACP session. §10/§11 blur projection (observability) with execution (kernel-driven).
- **Default:** first release = canonical schema + reducer + **projection** of ACP activity + deterministic-node execution only (validation/join/policy). Semantic execution stays inside the ACP agent, recorded via effect ledger. Hosted stateless mode applies to deterministic transitions and reconciliation, not to driving ACP sessions. Full Petri execution is a later, separately-decided stage.

### J. Dual-dialect persistence
- **Unclear:** “SQLx migrations tested on SQLite and Postgres” — one migration set cannot literally serve both (JSONB/TIMESTAMPTZ/BOOLEAN/`SKIP LOCKED` vs SQLite TEXT/integer/no skip-locked). Event-sequence allocation and lease claiming differ.
- **Default:** two migration directories (`migrations/sqlite`, `migrations/postgres`) generated from one logical schema, dialect-specific claim/sequence queries behind the store trait, CI runs both (Postgres as a service container). IDs opaque TEXT/UUID, timestamps RFC3339 UTC (TEXT in SQLite, TIMESTAMPTZ in Postgres).

### K. Auth bootstrap UX
- **Unclear:** default/bootstrap key for Tauri/local — generated where, stored where (browser localStorage is XSS-exposed), rotated how? `RAXOR_API_KEYS` token-or-hash format ambiguous.
- **Default:** server generates a bootstrap key on first run into the lake dir with `0600` perms (or OS keychain under Tauri), UI receives it via local bridge/loopback pairing, never bundled in JS. Env bootstrap accepts hashes only (`id:sha256:scopes:expires`), plaintext only via admin API response shown once.

### L. Lake / artifacts API shape
- **Unclear:** `POST /artifacts` payload (multipart vs JSON+base64 vs tus), size/type limits, `RAXOR_LAKE_DIR` required-but-no-default first-run UX, artifact vs workspace file distinction.
- **Default:** multipart upload, server-generated `storage_key`, SHA-256 content hash, default 100 MiB cap configurable, lake dir defaults to an app-data path for local/Tauri with the env var overriding (ADR says required — relaxing this needs LI’s explicit OK; otherwise first run fails closed with a clear message).

### M. Packages, CLI, Tauri layout, license (blocking for publishing, not for Wave 0–3)
- **Unclear:** no license specified for a public repo that will publish to npm/crates.io; `@raxtor/react` package name is implied but never stated (directory is `packages/raxor-react/`); `npx @raxtor/ui` behavior undefined (launch server? download binary? scaffold?); monorepo shape has no `src-tauri`/desktop app; npm org `@raxtor` ownership and crates.io name availability unverified; Vercel project/team and Apple signing are LI’s accounts.
- **Default:** LI picks license (recommend MIT OR Apache-2.0, Rust-ecosystem standard); `@raxtor/react` + `@raxtor/ui` names confirmed; CLI = downloads/launches the matching `raxor-server` binary and opens the UI (define in Wave 5); add `apps/raxor-desktop/` (Tauri v2, sidecar = `raxor-server`); CI workflows written by Muse, registry trusted-publishing setup done by LI in npm/crates.io/Vercel/Apple consoles — Muse cannot complete those account steps.

### N. Naming
- **Unclear:** RAXOR (product/repo/crates) vs `@raxtor/*` (npm scope) — intentional or typo that will propagate into every package name?
- **Default:** intentional, as ADR §14/§19 say “`@raxtor` npm scope aligned”. Confirm once, then freeze.

### O. Push mechanics
- **Unclear:** ADR says “Muse is authorized to push directly” and mentions `GITHUB_TOKEN`. This VM has no git credentials for direct push; the GitHub connector’s `push_files` needs LI’s approval card per push (and a previous push_files approval timed out on 2026-11-26 — that route was abandoned then).
- **Default:** build locally in `~/workspace/raxor`, commit per wave, push via connector `push_files` with LI approving each wave push, or hand LI a patch/archive to push from his Mac (the proven route). No `GITHUB_TOKEN` pasted in chat, ever.

---

## 3. Proposed execution waves (each gated, reported with counts)

- **Wave 0 — Foundations:** repo scaffold (pnpm workspace, Rust workspace, `rust-toolchain.toml`), ADR + this clarification record committed under `docs/`, license (once chosen), CI skeleton (fmt/clippy/lint/typecheck), ACP pin recorded. ACP check: stable wire protocol is v1; the official Rust SDK `agent-client-protocol` is at 5.10.0 on crates.io with v2 behind `unstable_protocol_v2` — pin exact SDK + schema versions at scaffold time and re-verify, since this train moves fast.
- **Wave 1 — Server core:** migrations (SQLite + Postgres), auth (bootstrap/admin/scopes), workspaces/worktrees/hosts, conversations/sessions/runs/profiles/policies CRUD + archive/restore, OpenAPI, health/readiness. Gate: migration tests both dialects in CI, CRUD/auth tests green.
- **Wave 2 — ACP↔AG-UI bridge:** fake ACP agent (stdio), ACP client (initialize/session/prompt/update/permission/cancel, batch rejection, timeouts), `POST /ag-ui` SSE, event envelope persistence, cursor replay/snapshot, approvals + capability grants. Gate: deterministic protocol/E2E tests green.
- **Wave 3 — Real agent + UI:** Copilot CLI stdio integration (gated live test), `raxor-ui` + `@raxtor/react` chat/approval/artifact views, workspace containment enforcement + tests. Gate: Playwright deterministic E2E green; live Copilot smoke documented.
- **Wave 4 — Workflow:** Petri schema/reducer/projection, fan-out/merge/join, effects/leases/fencing, retry/cancellation, in-process worker; hosted stateless adapter for deterministic transitions. Gate: reducer/lease/effect tests green.
- **Wave 5 — Distribution:** remote ACP transports, Tauri macOS (unsigned draft first), `@raxtor/ui` CLI, npm/crates.io/Vercel workflows, release dry-run. Gate: dry-run artifacts produced; publishing only on LI’s tag + registry setup.

## 4. Decisions LI needs to make (bundle-approvable)

1. Workspace model as corrected above (reusable + per-conversation worktree, no `workspace_grants`).
2. Wave slicing instead of one-shot “first release”, starting Wave 0+1.
3. Single-tenant first release with `owner_id` reserved; scopes `read/run/approve/admin`.
4. Copilot CLI stdio as first real agent; remote ACP deferred behind interface.
5. Petri = projection + deterministic execution first; full execution later.
6. License choice; `@raxtor` spelling intentional; CLI behavior deferred to Wave 5 definition.
7. Attach the missing inputs (ui-handoff spec / RIGA conventions) or accept invented UI.
8. Push route: connector approval per wave vs Mac archive/patch.
