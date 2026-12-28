# Direct LLM executor — standalone OpenAI-compatible servers

RAXOR can run a profile directly against an LLM served by a
**standalone OpenAI-compatible HTTP server**: oMLX or MLX-LM on a
Mac, Ollama, LM Studio, hosted OpenAI, or anything else speaking
`POST {base_url}/chat/completions` (streaming) + `GET
{base_url}/models`.

There is **no embedded GGUF / llama.cpp engine in RAXOR** and no
model fitting/downloading: the model server is its own process
that you start, load models into, and stop. The old GGUF
`POST /api/v1/local-model/preflight` endpoint is removed;
`raxor-execution::local_model` remains only as deprecated,
unreferenced decision logic.

A profile with `executor_kind='llm'` executes in two places, both
without any ACP session:

- **Chat**: sending a message in a conversation bound to an LLM
  profile streams the completion over AG-UI
  (`RUN_STARTED` / `STATE_SNAPSHOT` with `executorKind:"llm"`, the
  model and the offered tools / `TEXT_MESSAGE_*` deltas /
  `TOOL_CALL_START|ARGS|END|RESULT` for tool calls /
  `RUN_FINISHED`, or `RUN_ERROR` on provider failure).
  User/assistant messages (including tool-call parts, so reload
  restores the tool timeline) and a provider run row
  (`acp_session_id` NULL) persist like any chat run. History sent
  to the provider is bounded: profile `instructions` as the
  system message, then the last 40 persisted user/assistant text
  messages (each truncated to 8000 chars; prior tool calls enter
  only as a labelled one-line summary), the new prompt last.
- **Workflow `raxor.agent_task`**: a transition whose
  `profile_id` names an LLM profile sends the same bounded
  context package the ACP path would transmit, as chat messages
  (instructions as system, package as user), then runs the same
  tool loop as chat. Output anchors mirror the ACP shape with
  `executor_key: "llm"`, null session ids,
  `llm_preset`/`llm_base_url`/`llm_model`, real
  `tool_call_ids`/`approval_ids`, `llm_turns`, and aggregate
  provider usage. Subagent-dispatch children with an LLM
  `profile_id` take the same path. Cancellation (workflow cancel
  / executor cancel) aborts the loop; the transition timeout
  bounds execution time, approval waits excluded.

## Starting a local server (generic)

Use whichever you already run; defaults below match the presets.
Model ids are whatever the server reports on `GET /v1/models` —
run the health check (below) and copy an id from there.

| Server | Start (generic) | Default base URL |
| --- | --- | --- |
| oMLX (Apple Silicon) | oMLX menu-bar app → Start Server, or `omlx serve` | `http://127.0.0.1:8000/v1` |
| MLX-LM | `mlx_lm.server --model <hf-repo-or-path>` | `http://127.0.0.1:8080/v1` |
| Ollama | `ollama serve` (+ `ollama pull <model>`) | `http://127.0.0.1:11434/v1` |
| LM Studio | Load a model → Developer tab → Start Server | `http://127.0.0.1:1234/v1` |
| OpenAI | hosted | `https://api.openai.com/v1` |

Check from a shell first if unsure:
`curl http://127.0.0.1:8000/v1/models`.

## Profile fields (migration 0019)

Profiles gain LLM fields; they round-trip through the normal
profile create/patch-revision API (snake_case or camelCase):

| Field | Meaning |
| --- | --- |
| `executor_kind` | `acp` (default) \| `workflow` \| `llm` |
| `llm_preset` | `omlx` \| `mlx-lm` \| `ollama` \| `lm-studio` \| `openai` \| `generic` (optional label; the fields below are authoritative) |
| `llm_base_url` | **Required for `llm`.** API root, e.g. `http://127.0.0.1:8000/v1`. A trailing `/chat/completions` or `/models` is stripped; `/v1` is never invented. Credentials must not be embedded in the URL. |
| `llm_model` | **Required for `llm`.** Model id as reported by `/models`. Mirrored into `model_id` for existing model-pill reads. |
| `llm_api_key_secret_ref` | Optional reference to the API key: `env:NAME` or bare `NAME`, naming an environment variable in the **raxor-server** process environment. The key itself is never stored, returned, or logged. |
| `llm_temperature` | Optional, 0–2. Omitted from the request when unset (server default applies). |
| `llm_max_tokens` | Optional positive integer (`max_tokens`). When unset: 4096 in local mode (below), otherwise omitted (provider default). |
| `llm_tools_json` | Optional tool-loop config (migration 0020); see "Agent tool loop" below. Null = defaults. |
| `agent_id` | Optional/empty for `llm` (stored `''`), as for workflow profiles. |
| `instructions` | Existing profile field; sent as the system message. |

Validation: `llm` requires `llm_base_url` + `llm_model`; unknown
presets, malformed secret refs, out-of-range temperature and
non-positive `llm_max_tokens` are rejected at save time. The env
var named by a secret ref does **not** need to exist at save time;
health/chat/workflow calls fail with a clear message naming the
variable if it is unset — never a silent unauthenticated call.
With no secret ref, no `Authorization` header is sent (the normal
local-server case).

Example:

```json
POST /api/v1/profiles
{
  "id": "omlx-local",
  "name": "oMLX local",
  "executor_kind": "llm",
  "llm_preset": "omlx",
  "llm_base_url": "http://127.0.0.1:8000/v1",
  "llm_model": "<id from /v1/models>"
}
```

Hosted example: same shape with `llm_preset: "openai"`,
`llm_base_url: "https://api.openai.com/v1"`, and
`llm_api_key_secret_ref: "env:OPENAI_API_KEY"` after exporting
`OPENAI_API_KEY` where raxor-server runs.

## Presets + health endpoints

```
GET  /api/v1/llm-providers/presets
  -> [{ "id", "label", "base_url", "default_model",
        "api_key_required", "notes" }, ...]        (bare array)

POST /api/v1/llm-providers/health
  { "base_url": "...", "api_key_secret_ref": "env:NAME" }   (ref optional;
                                                              camelCase ok)
  -> { "ok": bool, "status": number|null, "models": ["id", ...],
       "error": string|null, "base_url": "<normalized>" }
```

Health performs `GET {base_url}/models` with a 5s timeout. A
well-formed request always returns HTTP 200: unreachable server,
provider HTTP error, and missing secret env var are health
*results* (`ok:false`, `status` null when no response arrived,
humanized `error`). Presets are starting points for the editor to
copy into editable profile fields — `base_url` stays editable,
and `default_model` is currently `null` for every preset (pick
from the health check's model list).

Selecting an LLM profile does not seed an ACP session:
`POST /conversations/{id}/acp-session` answers from the profile
(`state.executorKind:"llm"`, `state.model`, `state.llm{preset,
baseUrl, model}`) for the composer model pill, and
`acp-mode`/`acp-config` return 400 (ACP-only concepts).

## Agent tool loop (Wave A)

With tools enabled (the default), the provider is sent
OpenAI-compatible function definitions (`tools` +
`tool_choice:"auto"`) and may answer with `tool_calls`; RAXOR
executes them server-side and loops model -> tools -> model.
Streamed tool-call fragments, whole-call chunks, object
`arguments`, missing ids, and legacy `function_call` are all
normalized. A model/server without function calling simply never
calls tools; disable tools on the profile if a server rejects the
`tools` field itself. When no tools are offered (disabled, or no
workspace bound and no MCP servers) a provider `tool_calls` reply
fails with an explicit unsupported error, as before.

### Builtin tools (bound workspace only)

`read` / `write` / `edit` / `grep` (literal substring) / `glob` /
`bash`, offered only when a workspace/worktree is bound to the
conversation (chat) or run/conversation (workflow) — the binding
is the authorization grant. Every file path is canonicalized and
must stay inside the bound root (`..` traversal and symlink
escapes are rejected, including after parent-directory creation);
reads/writes and tool results are size-capped; `bash` runs
`sh -c` with cwd = root, an environment allowlist
(PATH/HOME/LANG/TZ/USER/SHELL/TERM + `RAXOR_WORKSPACE`), output
caps, and a timeout that kills the process group.

**Honest sandbox limit:** `bash` and MCP servers spawn through
the sandboxed executor (docs/SANDBOX.md). Under the default
explicit `RAXOR_SANDBOX_BACKEND=none` they are ordinary child
processes of raxor-server: an approved command runs with the
server user's permissions and can read/write outside the root
and reach the network. Under
`RAXOR_SANDBOX_BACKEND=auto|sandbox-exec|bwrap` writes are
confined to the root + per-run tmp, network is denied by
default, quotas/env allowlist apply, and an unavailable backend
refuses execution instead of falling back. Escape evidence is
the L4 Mac gate (docs/VERIFY.md R4), not yet claimed. The file
tools keep canonical containment either way; there is a TOCTOU
window between path resolution and file access if another
process swaps symlinks concurrently.

### Approvals and grants

Effect classes map to the profile's approval policy rules:
read-only tools `readOnly` (default allow), `write`/`edit` and
MCP tools `mutating` (default approval), `bash` `shell` (default
approval); each rule may be `allow|approval|deny`. Approval is
the durable machinery: an `approvals` row (capability `fs.read` /
`fs.write` / `shell.exec` / `mcp.<server>.<tool>`) decided via
`POST /api/v1/approvals/{id}/decision` or the inline approval
card / Approvals queue. In chat the AG-UI stream stays open while
the card decides, then the loop continues in the same run (no
resume run); in workflows the gate is `wait_for_gate`, identical
to script handlers. `always_allow` records a capability grant
(session/workspace/conversation scoped, path-scoped for file
tools) that later matching calls reuse with an
`raxor.approval.auto_granted` note. Denied/timed-out calls return
an error tool result so the model can adapt; they never execute.
Approval wait (default cap 3600s) does not consume the execution
deadline (chat: profile `execution_deadline_secs`, default 1800s;
workflow: transition timeout). If
raxor-server restarts while a chat approval is pending, the loop
task is gone: the approval row remains decidable but nothing
resumes that run (re-send the prompt) — the same in-process limit
as parked ACP permissions.

### MCP servers (stdio)

Configured per profile in `llm_tools_json.mcp_servers`:
`[{name, command, args?, env?, enabled?}]`. The server spawns the
command (cwd = bound root, env allowlist as bash plus configured
vars), speaks MCP JSON-RPC over stdio (`initialize`,
`notifications/initialized`, `tools/list` with pagination,
`tools/call`), and namespaces tools `mcp__<server>__<tool>`.
`env` values are secret references only (`env:NAME`), resolved
from the raxor-server environment at spawn; plaintext values are
rejected at profile save. MCP tools are classified conservatively
as mutating (approval) unless annotated `readOnlyHint: true`
without `destructiveHint`. A configured server that fails to
spawn/initialize/list fails the run visibly (`llm_config`) rather
than silently running without its tools. HTTP/SSE MCP transports
are not supported yet.

### Iteration, context, usage

`llm_tools_json` fields (all optional): `enabled` (default true),
`builtin` (array subset, `"all"`, or `"none"`), `mcp_servers`,
`max_turns` (default **60**, model turns), `max_tool_calls`
(default 300), `execution_deadline_secs` (default **1800**, whole
chat run, approval waits excluded), `per_turn_timeout_secs`
(default **600**, one provider response), `context_window_tokens`
(default 64000), `compaction_trigger_percent` (default 80),
`compaction_enabled` (default true), `output_reserve_tokens`
(default 4096), `max_retries` (default 2), `context_budget_chars`
(legacy explicit cap), `tool_result_max_chars` (default 30000),
`bash_timeout_ms` (default 120000), `approval_timeout_secs`
(default 3600), plus the local-mode keys `local_mode`,
`prefill_watchdog_secs`, `heartbeat_secs`, `adaptive_context`
(next section). All are per-profile and editable in the profile
editor; unknown keys/tools and out-of-range values are rejected at
save time. Workflow `agent_task` runs keep the transition timeout
as their execution cap; the autonomous reviser keeps its bound.

Timeout and cap stops are human and **resumable**: progress (text,
tool parts, approvals) stays in the conversation, the error says
which limit was hit and how to raise it, and a Continue button /
sending "continue" resumes in a fresh run. Pending calls at the
turn cap are not executed.

Best-practice choices (2026-12-27):

- **Loop / no-progress detection**: an identical tool call returning
  an identical result 3 times injects a labelled nudge to change
  approach; 5 times stops resumably. Three consecutive all-error
  tool turns nudge; five stop resumably.
- **Tool-result truncation**: head+tail (70/30) with a labelled
  elision, so structure and trailing errors both survive.
- **Context budget allocation**: output tokens are reserved first
  (`output_reserve_tokens`), then the trigger percent applies to
  the usable input window; an explicitly set legacy
  `context_budget_chars` caps it further. Estimation is ~4
  chars/token, labelled as an estimate.
- **Structured compaction** (OpenCode format): at the trigger,
  older messages are replaced by one labelled summary with
  headings Objective / Requirements / Decisions / Work State
  (Completed / Active / Blocked) / Next Move / Relevant Files /
  Important Context. Recent turns stay verbatim (last 6 messages,
  expanded to the whole last user turn within 40% of the trigger).
  The summarizer is the same provider; on failure or invalid shape
  a deterministic structured fallback (mechanically extracted
  objective/requirements/tool calls/errors/files) is used and
  labelled as such. Provenance (method, messages compacted, chars
  before/after, trigger) rides in the summary header, the chat
  `raxor.compaction` note (expandable summary), the Petri
  compaction transition (context version unchanged, provenance
  append), and workflow `ContextCompacted` events. Exact prior
  tool outputs are not retained — the model re-reads files.
- **Prompt-cache-friendly prefix stability**: system instructions
  and the tools note are fixed at run start (no timestamps/random
  ids), tool definitions are sorted by name, and history order is
  append-only between compactions.
- **Retry/backoff**: transient provider errors (429/5xx/transport)
  retry per turn with exponential backoff + jitter
  (`max_retries`, default 2), only when nothing was emitted that
  turn, so a retry never duplicates text or tool calls. Retries
  surface as `raxor.retry` notes. Auth/config errors never retry.
- **Token accounting**: usage is recorded per provider request
  (`request_order` = turn; compaction summarizer = order 0);
  absent usage stays unknown, never estimated or zero-filled.

Example profile with tools + one MCP server:

```json
POST /api/v1/profiles
{
  "id": "omlx-agent",
  "name": "oMLX agent",
  "executor_kind": "llm",
  "llm_preset": "omlx",
  "llm_base_url": "http://127.0.0.1:8000/v1",
  "llm_model": "<id from /v1/models>",
  "llm_tools_json": {
    "enabled": true,
    "builtin": ["read", "write", "edit", "grep", "glob", "bash"],
    "max_turns": 60,
    "mcp_servers": [
      {"name": "fs", "command": "mcp-server-filesystem", "args": ["."],
       "env": {"TOKEN": "env:MY_MCP_TOKEN"}}
    ]
  }
}
```

The profile editor exposes the same surface: enable checkbox,
builtin tool checkboxes, max turns, execution/per-turn deadlines,
context window + compaction trigger/enable, max retries, the
local-mode toggle + prefill watchdog / heartbeat / adaptive
context fields, and the MCP servers JSON.

## Local-mode robustness: oMLX under a memory guard

The shape this is built for (LI's Mac, 2026-12-27):

```sh
omlx serve --port 8080 --memory-guard safe --memory-guard-gb 25
```

with a model whose context window is 64k (e.g. `"context": 65536`
in `/v1/models`). Under a memory guard, prefilling a large KV
cache is slow and — the nasty part — *silent*: the request is
accepted, then no token arrives for minutes, so a client with an
ordinary first-token/idle timeout kills a healthy run, and a user
watching a static spinner cannot tell "prefilling" from "hung".

RAXOR's answer is **local mode**, on by default for the local
presets (`omlx`, `mlx-lm`, `ollama`, `lm-studio`) and opt-in for
`generic`/`openai` via `llm_tools_json.local_mode`. When a key is
unset, local mode changes these server defaults (an explicit
profile value always wins; `local_mode: false` opts out entirely):

| Knob | Local default | Normal default |
| --- | --- | --- |
| `compaction_trigger_percent` | 50 | 80 |
| `tool_result_max_chars` | 12000 | 30000 |
| `output_reserve_tokens` | 2048 | 4096 |
| `llm_max_tokens` (when unset) | 4096 | omitted |
| `prefill_watchdog_secs` | 240 | — |
| `heartbeat_secs` | 10 | — |
| `adaptive_context` | true | — |

What that buys, per turn, while waiting for the first token:

- **Heartbeat, not silence.** Every `heartbeat_secs` the server
  emits a transient AG-UI `CUSTOM` event named `raxor.prefill`
  with `{detail, phase, elapsedSecs, estimatedInputTokens, turn}`
  (`phase` is `connecting` | `prefill` | `generating`). The chat
  renders the latest one as a single muted status line
  ("Prefilling prompt on local model… · 42s elapsed · ~38,000
  input tokens (est.) · turn 3") and clears it on the first
  text/tool output or when the run finishes. Heartbeats are
  **transient only** — never persisted to history, so a reload
  shows no heartbeat clutter.
- **A watchdog sized for prefill, not for streaming.** Only if no
  first token arrives within `prefill_watchdog_secs` does the turn
  give up (resumably, like other limit stops — progress stays in
  the conversation, "continue" resumes). Raise it for very large
  contexts under a tight memory guard; lower it if you would
  rather fail fast. It does not replace `per_turn_timeout_secs`,
  which still bounds the whole provider response.
- **Less to prefill.** Compacting at 50% of the effective window instead of 80%, capping
  tool results at 12000 chars, reserving only 2048 output tokens,
  and defaulting `max_tokens` to 4096 all keep the prompt (and
  therefore the KV cache the guard must hold) smaller.
  `adaptive_context` (default on in local mode) lets the server
  adapt the context budget for local prefill behaviour; turn it
  off to pin the static budget.

Tuning knobs (profile editor → LLM fields, or `llm_tools_json`):
**Local mode** toggle, **Prefill watchdog seconds**,
**Heartbeat interval seconds**, **Adaptive context** toggle.
Blank/unset means "server default for the preset"; an explicit
value — including local mode off on an oMLX profile — is saved and
round-trips. The max-tokens field shows the 4096 local default as
its placeholder hint.

Honest limits: the heartbeat proves RAXOR is still waiting, not
that the model server is making progress — a genuinely wedged
server still burns the full watchdog. Estimated input tokens are
the usual ~4-chars/token estimate, labelled as such. This is
VM/fake-provider verified only; the real oMLX memory-guard run is
LI's Mac evidence (L3, see docs/VERIFY.md) and is **not**
Mac-verified yet.

## Usage accounting

Requests ask for `stream_options.include_usage`. Provider-reported
`prompt_tokens`/`completion_tokens`/`cached_tokens` are recorded
in the usage ledger (`api: "openai-compatible"`, provider = preset
or `openai-compatible`, model as reported), one row per provider
request (`request_order` = tool-loop turn), linked to the
run/conversation in chat and to task + provider run + workflow
run in workflows. If the provider sends no usage, the record
still exists with every count unknown (NULL, completeness
`unknown`) — never estimated, never zero-filled. Cost is never
derived (no pricing table).

## Limits (honest)

- **Function calling is provider-dependent.** The loop speaks
  OpenAI-compatible `tools`/`tool_calls`; whether a given
  oMLX/MLX-LM/Ollama/LM Studio model actually emits well-formed
  calls depends on the model + server. Malformed arguments return
  an error tool result; a `finish_reason:"tool_calls"` with no
  parseable call fails visibly. No embeddings.
- Attachments/images in chat are not forwarded to the provider;
  only message text is sent. Prior tool calls enter later-turn
  history only as a labelled summary, not raw results.
- Branch forks / frontend-tool continuations are ACP concepts and
  do not apply; an LLM chat run uses the bounded persisted history
  described above.
- A provider that ignores `stream: true` and answers one JSON
  body is read whole (tool calls included). Chat runs use the
  profile execution deadline (default 1800s, approval waits
  excluded);
  `POST /runs/{id}/cancel` aborts the loop. Workflow tasks use
  the transition timeout the same way.
- `bash`/MCP are not OS-sandboxed (see above); grep is literal
  substring, not regex; MCP is stdio-only; a server restart
  during a pending chat approval does not resume the run.
- Error classes in workflows: `llm_config` (bad/missing profile
  fields, secret env var, or MCP spawn failure, non-retryable),
  `llm_provider_error` (transport/HTTP/provider error, retryable),
  `llm_unsupported` (tool_calls with no tools offered),
  `llm_iteration_cap`, plus the usual `cancelled`/`timeout`.

## Provenance

Written for RAXOR as a minimal OpenAI-compatible client
(`crates/raxor-server/src/llm.rs`). RIGA's provider loop
(`crates/riga-server/src/ws.rs`, baseline `7f0bc6e`, MIT) was read
as a reference for endpoint normalization and
`stream_options.include_usage`; no RIGA code is copied, and its
tool loop/session ownership is not borrowed — RAXOR remains
authoritative for conversations, workflow runs, and usage.

## Judge / reviser profiles (Wave C autonomous conversion)

A direct-LLM profile can be designated as the judge and/or
reviser for autonomous conversion (`docs/WORKFLOW-AUTONOMOUS.md`):
the judge scores dry-run output against the source chat answer
(strict-JSON verdict, configurable threshold; judge failure is
inconclusive, never a pass), and the reviser proposes repaired
template JSON — with the Wave A tool loop restricted to readonly
builtin tools (read/grep/glob, MCP dropped) when tools are
enabled and a workspace is bound. ACP profiles cannot judge or
revise in the loop. Judge/reviser usage is recorded in the usage
ledger like any other direct-LLM request.

### Coding within a local memory limit (2026-12-28)

LI's oMLX logs: advertised 1M window, 53k used, prefill already
throttled at a 28GB ceiling (model 16.88GB, predicted +8GB);
prefix cache reused only 2,048/15,743 tokens (diverging at
2,738); aborted requests re-prefilled ~13k tokens near from
scratch. A hard 32k cap is too small for coding, so instead:

- **Memory-aware effective window** (not the advertised one):
  `effective_context_window_tokens` wins; else
  `local_memory_budget_gb` / `kv_kb_per_token` derives it
  (e.g. 8 GiB / 128 KiB = 65,536); else local mode defaults to
  65,536. Compaction trigger (local default **50%**) and the
  context ring use the effective window, with a visible warning
  when it is materially below the configured window. Raise the
  effective window/budget if the machine holds more — no hard cap.
- **Stable-prefix discipline**: system messages first (deduped),
  tool schemas sorted by name with canonical JSON key order,
  volatile steer/nudge/working-set content appended at the tail
  only — so oMLX prefix/KV cache can actually reuse the prefix.
- **Abort-retry only materially smaller**: stall/overflow retry
  happens only when compaction shrinks the request >=25%;
  otherwise a resumable stop explains why. Local transient
  retries are skipped for large requests (same-size re-prefill).
- **Working set**: files read/edited are tracked as
  outline+digest+hash (modified flagged); delta snapshots are
  appended at the tail. Re-read a section on demand instead of
  holding file bodies in KV.
- **Tool-result externalization**: large local results are stored
  as Artifact tokens in the token lake; context keeps an excerpt
  + `recall` reference (`recall {ref}` / `recall {query}`).
  Exports redact text fields by default (best-effort).
- **Delegate offload**: `delegate {task, max_turns}` runs a
  bounded fresh-context subagent (same tools minus delegate,
  approvals still gated) and returns only its summary — library
  study/search/verification stays out of the parent context.
  Workflow `agent_task` transitions remain the durable offload.
- **Compaction preserves code state**: first user objective
  verbatim (capped), modified files, test/build commands, and
  externalized refs survive in the structured summary.

Honest limits: KV KiB/token is model/quantization-specific and
user-measured (no universal value); delegate nested approvals are
conversation approvals without workflow gate events (v1);
externalization needs a resolvable owner or it truncates labelled.
VM/fake-provider verified only — L3 Mac evidence owed.
