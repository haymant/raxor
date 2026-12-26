# Sandboxed executor backend (RSI R4)

Status: **VM-green code / escape gate BLOCKED-ON-MAC (L4)**.
Policy, backend command construction, quotas, env/filesystem
allowlists, fail-closed resolution, the status endpoint, and
the UI surface are implemented and VM-tested. Whether
macOS `sandbox-exec` actually stops symlink, path-traversal,
and network-egress escapes is **not** claimed: that is the L4
gate in `docs/VERIFY.md` (R4 section), to be run by LI on the
Mac and pasted back. R4 is not green until that evidence
exists (docs/TEST-PROFILE.md). The VM cannot prove it —
bubblewrap/Docker namespace behaviour there is not the Mac
Seatbelt behaviour being gated.

## What runs through the executor

Every child process spawned for untrusted-ish work goes through
`crates/raxor-server/src/sandbox.rs` (`SandboxExecutor`):

| Kind | Call site | Filesystem allowlist (sandboxed) | Network declared |
|---|---|---|---|
| `script_handler` | `handler_registry::run_script_process` | rw: handler tmp dir (+ workspace if `permissions.workspace = write`); ro: script cache dir (+ workspace if `read`) | `permissions.network` |
| `bash` | `llm_tools::tool_bash` | rw: bound workspace/worktree root + per-run tmp | no |
| `mcp_server` | `llm_tools::McpClient::spawn` | rw: bound root (none bound → only per-run tmp) + per-run tmp | no |
| `adaptation_test` | `r3::run_adaptation_test` | rw: adaptation test dir + per-run tmp | no |

Git operations, ACP agents, and the fake agent are operator/
agent processes, not executor children, and are unchanged.

## Backends

Configured by `RAXOR_SANDBOX_BACKEND`:

- `none` (**default, explicit**): current behaviour. Children
  run as the server user with cwd/env containment and approval
  gates only. Choosing it is a visible policy decision — the
  Workspace dialog and `GET /api/v1/sandbox/status` say
  "unsandboxed", and handler output metadata records
  `sandbox.backend = "none"`. Existing installs do not change
  behaviour on upgrade.
- `auto`: the platform sandbox (`sandbox-exec` on macOS,
  `bwrap` on Linux), **required**.
- `sandbox-exec`: macOS Seatbelt. A generated profile
  (`(deny default)`, process-exec/fork, sysctl-read,
  mach-lookup, file-read-metadata, device literals, file-read
  system dirs + read-only allowlist + read/write allowlist,
  file-write only the read/write allowlist, network denied
  unless policy allows) is passed as `sandbox-exec -p <profile>`.
- `bwrap`: Linux bubblewrap. User/pid/ipc/uts namespaces,
  `--die-with-parent --new-session`, fresh `/proc`, minimal
  `/dev`, tmpfs `/tmp`, system dirs `--ro-bind-try`, read-only
  allowlist `--ro-bind`, read/write allowlist `--bind` (last,
  so it overlays), `--chdir` to the bound cwd, and
  `--unshare-net` unless network is allowed. This is the
  landlock-style filesystem allowlist expressed as bind mounts;
  a native Landlock backend (pre-exec ruleset) is future work,
  not claimed here.

**Fail closed.** When policy requires a sandbox (`auto`, an
explicit sandbox backend, `RAXOR_SANDBOX_REQUIRE=1`, or an
invalid backend value) and it is unavailable — wrong platform,
binary not on PATH — execution is refused with
`sandbox_unavailable` and an actionable message. It never
falls back to running unsandboxed. The status endpoint shows
the same resolution error, so the misconfiguration is visible
before anything runs.

## Policy

- **Network** (`RAXOR_SANDBOX_NETWORK`, default `deny`):
  sandboxed children get no egress. `declared` honours a
  script handler's declared `permissions.network = true`
  (bash/MCP/adaptation never declare, so they stay denied);
  `allow` permits egress for every kind. Proxy env vars are
  stripped whenever egress is denied. Under `none` nothing is
  enforced and status/metadata say so.
- **Filesystem**: read/write only the bound worktree/workspace
  (per the table above) plus a per-run tmp dir under the system
  temp dir, removed when the child exits. Read-only only
  declared paths plus system dirs the interpreter needs
  (`/usr`, `/bin`, `/etc`, `/System`, `/Library`,
  `/opt/homebrew`, …) and the resolved program's directory.
  Allowlist paths are canonicalised first, so a symlinked
  worktree path grants its real target only, and a missing
  allowlist path is an error, not a guess. The user's home is
  never allowlisted.
- **Env**: cleared, then the base allowlist
  `PATH HOME LANG TZ USER SHELL TERM` from the server env, then
  exactly the caller-declared vars (handler-declared env —
  still never in dry runs — MCP secret refs, `RAXOR_*` run
  metadata). Sandboxed `HOME`/`TMPDIR` point at the per-run
  tmp dir unless the caller's `HOME` is already inside the
  read/write allowlist (script handlers); `SSH_AUTH_SOCK` and
  `DISPLAY` are removed.
- **Quotas** (`RAXOR_SANDBOX_*`, clamped; zero never means
  unlimited): wall time 600s and output 4 MiB cap the caller's
  requested timeout/output (effective values are returned to
  the caller, which enforces them as before); CPU 300s,
  memory 2 GiB, file size 256 MiB, open files 1024, processes
  2048, core dumps 0 are applied via `setrlimit` in `pre_exec`
  for sandboxed backends. Honest limits: `RLIMIT_NPROC` counts
  every process of the real uid, so it is a blunt fork-bomb
  bound, not a per-tree count (raise
  `RAXOR_SANDBOX_MAX_PROCESSES` on a busy Mac); memory is
  `RLIMIT_AS` on Linux and best-effort `RLIMIT_DATA` on macOS,
  which macOS may ignore — the L4 run should note observed
  behaviour. A sandboxed `bash` also loses the user's git
  config (`HOME` is the tmp dir), so git inside the sandbox
  may need `-c user.name=…` or `safe.directory` handling.

## Configuration reference

```
RAXOR_SANDBOX_BACKEND=none|auto|sandbox-exec|bwrap   (default none)
RAXOR_SANDBOX_REQUIRE=1                              (refuse unsandboxed)
RAXOR_SANDBOX_NETWORK=deny|declared|allow            (default deny)
RAXOR_SANDBOX_CPU_SECS=300
RAXOR_SANDBOX_MEMORY_BYTES=2147483648
RAXOR_SANDBOX_MAX_PROCESSES=2048
RAXOR_SANDBOX_MAX_FILE_BYTES=268435456
RAXOR_SANDBOX_MAX_OPEN_FILES=1024
RAXOR_SANDBOX_MAX_WALL_MS=600000
RAXOR_SANDBOX_MAX_OUTPUT_BYTES=4194304
```

Recommended on the Mac once the L4 escape gate passes:
`RAXOR_SANDBOX_BACKEND=auto` (add
`RAXOR_SANDBOX_NETWORK=declared` if handlers legitimately need
egress). Until then, `auto` is available for the L4 test run
itself.

## Status surface

`GET /api/v1/sandbox/status` (authenticated) returns the
configured/resolved backend, resolution error if any, per-
backend availability, network/filesystem policy, env
allowlist, quotas, config warnings, and the escape-gate
status. The Workspace dialog renders it (read-only; policy is
server configuration, not an API write). Script-handler output
metadata (`_script_handler.sandbox`) records the backend,
network decision, allowlists, env names, and effective
timeout/output cap for every run.

## Evidence split

- **V (VM, done)**: policy parsing/clamping, fail-closed
  resolution matrix, network-policy matrix, Seatbelt profile
  generation (deny-default, write scoping, escaping), bwrap
  argv construction (unshare-net, bind order), env allowlist/
  proxy stripping/HOME redirection, canonicalisation through
  symlinks, quota plan + rlimits observed in a spawned child,
  status endpoint, JS summaries, Playwright status panel.
- **L4 (blocked-on-Mac, owed)**: `sandbox-exec` escape tests —
  symlink escape, `..` traversal, absolute-path read/write
  outside the allowlist, network egress (direct + DNS), plus
  positive controls (handler/bash/MCP still work sandboxed).
  Script and paste-back format: `docs/VERIFY.md` R4.
