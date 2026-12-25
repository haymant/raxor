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
  (`RUN_STARTED` / `STATE_SNAPSHOT` with `executorKind:"llm"` and
  the model / `TEXT_MESSAGE_*` deltas / `RUN_FINISHED`, or
  `RUN_ERROR` on provider failure). User/assistant messages and a
  provider run row (`acp_session_id` NULL) persist like any chat
  run. History sent to the provider is bounded: profile
  `instructions` as the system message, then the last 40 persisted
  user/assistant text messages (each truncated to 8000 chars), the
  new prompt last.
- **Workflow `raxor.agent_task`**: a transition whose
  `profile_id` names an LLM profile sends the same bounded
  context package the ACP path would transmit, as chat messages
  (instructions as system, package as user). Output anchors mirror
  the ACP shape with `executor_key: "llm"`, null session ids,
  `llm_preset`/`llm_base_url`/`llm_model`, and provider usage.
  Subagent-dispatch children with an LLM `profile_id` take the
  same path. Cancellation (workflow cancel / executor cancel) and
  the transition timeout abort the HTTP request.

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
| `llm_max_tokens` | Optional positive integer (`max_tokens`). Omitted when unset. |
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

## Usage accounting

Requests ask for `stream_options.include_usage`. Provider-reported
`prompt_tokens`/`completion_tokens`/`cached_tokens` are recorded
in the usage ledger (`api: "openai-compatible"`, provider = preset
or `openai-compatible`, model as reported), linked to the
run/conversation in chat and to task + provider run + workflow
run in workflows. If the provider sends no usage, the record
still exists with every count unknown (NULL, completeness
`unknown`) — never estimated, never zero-filled. Cost is never
derived (no pricing table).

## Limits (v1, honest)

- **Text only.** No tools/function calling and no embeddings. If
  a provider returns `tool_calls` anyway, the run fails with an
  explicit unsupported error (`llm_unsupported` in workflows)
  instead of silently dropping them. Use an ACP profile for
  tool-using agents. Consequently no approval/elicitation gates
  arise on the LLM path; workflow admission gates still apply
  before the transition runs.
- Attachments/images in chat are not forwarded to the provider;
  only message text is sent.
- Branch forks / frontend-tool continuations are ACP concepts and
  do not apply; an LLM chat run uses the bounded persisted history
  described above.
- A provider that ignores `stream: true` and answers one JSON
  body is read whole. Chat runs have a 300s ceiling;
  `POST /runs/{id}/cancel` aborts the request. Workflow tasks use
  the transition timeout.
- Error classes in workflows: `llm_config` (bad/missing profile
  fields or secret env var, non-retryable), `llm_provider_error`
  (transport/HTTP/provider error, retryable), `llm_unsupported`
  (tool_calls), plus the usual `cancelled`/`timeout`.

## Provenance

Written for RAXOR as a minimal OpenAI-compatible client
(`crates/raxor-server/src/llm.rs`). RIGA's provider loop
(`crates/riga-server/src/ws.rs`, baseline `7f0bc6e`, MIT) was read
as a reference for endpoint normalization and
`stream_options.include_usage`; no RIGA code is copied, and its
tool loop/session ownership is not borrowed — RAXOR remains
authoritative for conversations, workflow runs, and usage.
