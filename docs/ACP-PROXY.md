# ACP + LLM proxy mode

RAXOR as an ACP gateway: OpenCode/Copilot only speak ACP
over stdio, so other apps cannot reach them over HTTP.
RAXOR already spawns those agents and speaks ndJSON
JSON-RPC to them; the proxy is a thin HTTP transport over
that handle, exposing every registered ACP agent to other
apps with RAXOR API-key auth in front.

The same `--proxy` gateway also exposes the operator's
local OpenAI-compatible model server (Unsloth, Ollama,
LM Studio, …) under `/v1/*` (see "OpenAI-compatible LLM
proxy" below), so **one tunnel** (e.g. ngrok) serves both
ACP agents and local models to a remote RAXOR:

```
https://<assigned>.ngrok-free.app/acp/v1/copilot   ACP
https://<assigned>.ngrok-free.app/acp/v1/opencode  ACP
https://<assigned>.ngrok-free.app/v1/chat/completions
https://<assigned>.ngrok-free.app/v1/models
https://<assigned>.ngrok-free.app/v1/audio/speech
```

## Enable

```bash
raxor-server --proxy --port 8787              # all presets + registered agents, custom port
raxor-server --proxy --copilot --opencode     # only these presets
# env equivalent: RAXOR_ACP_PROXY=1 RAXOR_PROXY_AGENTS=copilot,opencode
# LLM proxy upstream (default http://127.0.0.1:8888 in proxy mode).
# Unsloth requires auth even on localhost (401 without token):
# get token from Unsloth Desktop settings/API, then
export UNSLOTH_TOKEN=sk-uxxxxx   # placeholder
curl http://127.0.0.1:8888/v1/models -H "Authorization: Bearer ${UNSLOTH_TOKEN}"
# --llm-key env:VAR = upstream token (preferred, secret not
# in argv); literal --llm-key <token> also accepted.
# Callers use the RAXOR key only; UNSLOTH_TOKEN stays local.
raxor-server --proxy --copilot --llm-url http://127.0.0.1:8888 --llm-key env:UNSLOTH_TOKEN --port 8787
raxor-server --proxy --llm ollama=http://127.0.0.1:11434 --llm-key ollama=env:OLLAMA_KEY --llm-url http://127.0.0.1:8888 --llm-key env:UNSLOTH_TOKEN
# env equivalents: RAXOR_LLM_PROXY_URL, RAXOR_LLM_PROXY_ROUTES (name=url per line),
# RAXOR_LLM_PROXY_KEY / RAXOR_LLM_PROXY_KEY_<NAME> (flag wins over env)
```

Preset CLIs (install + log in once; RAXOR starts their
ACP stdio automatically — never start ACP yourself):

| Flag | CLI | RAXOR spawns |
|---|---|---|
| `--opencode` | OpenCode | `opencode acp` |
| `--copilot` | GitHub Copilot CLI | `copilot --acp --stdio` |
| `--qwen` | Qwen Code (BYOK/local; free OAuth ended 2026-04) | `qwen --acp` |
| `--kimi` | Kimi Code CLI (free tier) | `kimi acp` |
| `--kilo` | Kilo Code CLI (free models) | `npx -y @kilocode/cli acp` |
| `--cline` | Cline CLI (free models) | `cline --acp` |
| `--goose` | Goose (BYO/free provider) | `goose acp` |
| `--vibe` | Mistral Vibe (free tier) | `vibe-acp` |
| `--antigravity` | Google Antigravity CLI (free weekly) | `agy acp` |
| `--amp` | Sourcegraph Amp ($10/day free) | `amp acp` |
| `--cursor` | Cursor CLI (free weekly) | `cursor-agent acp` |
| `--claude` | Claude Code (Zed adapter) | `npx -y @zed-industries/claude-code-acp` |
| `--codex` | Codex (Zed adapter) | `npx -y @zed-industries/codex-acp` |

Without `--proxy`, `/acp/v1/*` and `/v1/*` return 404.
(A preset flag or an `--llm*` flag also enables proxy mode.)

## Endpoints

All requests need `Authorization: Bearer <raxor-api-key>`
(`run` scope). `{agent_id}` is a registered agent id
(`fake`, `copilot`, `opencode`, or your own).

### Initialize (spawns the agent)

```bash
curl -X POST https://raxor.example.com/acp/v1/copilot \
  -H "Authorization: Bearer $RAXOR_KEY" \
  -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"initialize",
       "params":{"protocolVersion":1,"clientCapabilities":{},
                 "clientInfo":{"name":"my-app","version":"1"}}}'
# -> {"jsonrpc":"2.0","id":1,"result":{...agent capabilities...,
#     "_meta":{"raxorProxySessionId":"<id>"}}}
```

Keep `raxorProxySessionId`; send it as header
`x-raxor-acp-session: <id>` on every later request (or
`params._meta.raxorProxySessionId`).

### Session + prompt (SSE stream)

```bash
# session/new (plain JSON-RPC request/response)
curl -X POST .../acp/v1/copilot -H "x-raxor-acp-session: $SID" \
  -d '{"jsonrpc":"2.0","id":2,"method":"session/new",
       "params":{"cwd":"/abs/workspace","mcpServers":[]}}'

# session/prompt -> text/event-stream of JSON-RPC messages:
# session/update notifications, agent->client requests
# (session/request_permission, fs/*, terminal/*), then the
# final response {"id":3,"result":{"stopReason":"end_turn"}}
curl -N -X POST .../acp/v1/copilot -H "x-raxor-acp-session: $SID" \
  -d '{"jsonrpc":"2.0","id":3,"method":"session/prompt",
       "params":{"sessionId":"<acp-session-id>",
                 "prompt":[{"type":"text","text":"hello"}]}}'
```

### Discovery

`GET /acp/v1/agents` (run scope) lists the full preset
catalog + registered agents with measured `installed` /
`enabled` (selected) / `health`, quota-cooldown state,
delegate capabilities, and Beta/UCB stats per assignment.
Only entries with `assignable: true` (installed + enabled +
healthy, not quota-cooled) may be assigned or routed to;
`assignable_ids` lists them and `preset_catalog` is the
separate catalog. Catalog presence is not installation:
npx-launched presets (kilo `@kilocode/cli`, claude/codex
adapters) are installed only when the package is present
(npx cache / global `node_modules`) or a direct binary is
on PATH — the `npx` launcher shipping with Node does not
make kilo assignable on a host with only opencode+copilot
installed. A registered remote endpoint alone is
`remote_configured_unprobed`, not assignable. Quota
remaining/limit are provider-side and reported null/unknown
until a task metric observes them (docs/RSI-COORDINATOR.md).

### Answer agent→client requests

When the stream carries a request with an `id`
(permission, fs, terminal), answer it:

```bash
curl -X POST .../acp/v1/copilot/respond \
  -H "x-raxor-acp-session: $SID" \
  -d '{"id":<request-id>,"result":{"outcome":{"outcome":"selected","optionId":"allow-once"}}}'
# or {"id":<request-id>,"error":{"code":-32601,"message":"..."}}
```

### Cancel / close

- `session/cancel` as a notification (no `id`) → `202`.
- `DELETE /acp/v1/{agent_id}` with the session header
  drops the proxy session; agent stdin closes.
- Any other ACP method (`session/load`, `session/resume`,
  `session/set_mode`, `session/set_config_option`,
  `authenticate`, …) forwards as plain request/response.

## Semantics / limits (v1)

- One agent process per proxy session, spawned at
  `initialize` with cwd = RAXOR lake dir; `session/new`
  `cwd` is the agent session cwd as usual.
- Proxy sessions are in-process only: no persistence as
  RAXOR conversations, no survival across server restart
  (`proxy session not found` → re-`initialize`). The
  proxied app owns its session state; RAXOR owns process
  lifecycle, auth, transport.
- Multi-agent = multiple endpoints/sessions:
  `/acp/v1/copilot`, `/acp/v1/opencode`, … concurrently.
- Expose publicly only behind your API key + TLS (PaaS
  domain or Cloudflare Tunnel + Access). Anyone with the
  key can drive the agent with its full tool access.
- Verified with the fake ACP agent (initialize →
  session/new → prompt SSE → end_turn). Copilot/OpenCode
  use the identical transport; their permission/fs requests
  surface on the stream for the client to answer.

## Consuming HTTP ACP endpoints as profiles

RAXOR is also an HTTP ACP client: Agent dialog -> ACP
profile -> Add HTTP ACP agent (name, endpoint URL such as
`https://<assigned>.ngrok-free.app/acp/v1/copilot`,
optional key env var name). Stored as agent
`transport=remote-http`, `endpoint_ref=<url>`,
`env_refs_json={"api_key":"env:NAME"}`; key resolved from
server env, never stored. The client captures
`raxorProxySessionId` from initialize, sends
`x-raxor-acp-session` afterwards, and routes
agent->client responses to `{url}/respond`. Verified
RAXOR->RAXOR (proxy fake agent consumed as profile,
prompt streamed, RUN_FINISHED success).

> Workspace caveat: the ACP agent edits files where it
> runs. Remote HTTP ACP depends on the RAXOR server and
> the ACP services sharing the same workspace, typically
> a shared storage volume both mount. Same host + same
> filesystem needs no remote HTTP ACP: use a local stdio
> ACP profile. Otherwise the agent works on its own copy
> and Explorer/editor will not see its changes.

Remote cwd: session/new cwd must exist on the agent host.
env_refs_json {"cwd":"/path/on/agent/host"} overrides;
default "/" for remote transports (this server's workspace
path made Copilot fail "Directory does not exist").
Remote-HTTP client POSTs concurrently per message so
/respond flows mid-prompt-stream (sequential writer
deadlocked on permission requests). Verified e2e
2026-12-31: RAXOR profile -> ngrok -> home RAXOR proxy ->
Copilot CLI prompt RUN_FINISHED.

## OpenAI-compatible LLM proxy (`/v1/*`)

Passthrough to a local OpenAI-compatible server, same
`Authorization: Bearer <raxor-api-key>` auth (`run` scope
for every route, including `GET /v1/models`):

| Route | Notes |
|---|---|
| `GET /v1/models` | discovery: aggregated across upstreams **and** output modalities (below); named-route ids prefixed `name/` |
| `GET /v1/models?output_modalities=image\|audio\|video\|embedding\|decisions` | explicit modality filter, passed through per upstream |
| `GET /v1/models/{id}` | one model; URL-encode slashy ids (`unsloth%2FQwen4-…`), `route-name/<id>` hits a named upstream |
| `POST /v1/chat/completions` | JSON and SSE streaming (`stream: true`) chunked through |
| `POST /v1/completions` / `/v1/decisions` / `/v1/rerank` | JSON |
| `POST /v1/embeddings` | JSON; `model: "default"` = upstream default embedding model |
| `POST /v1/audio/speech` / `/v1/audio/generate` | binary audio response preserved |
| `POST /v1/audio/transcriptions` / `/v1/audio/translations` | multipart upload forwarded as-is |
| `POST /v1/images/generations` / `edits` / `variations` | JSON (incl. `b64_json`) |
| `POST /v1/videos` (+ legacy `/v1/videos/generations`) | async video job create |
| `GET`/`DELETE /v1/videos/{id}`, `GET /v1/videos/{id}/content` | job poll / cancel / download (`?upstream=name` for named routes; `Range` forwarded) |

Discovery semantics: Unsloth's default `GET /v1/models`
lists text/chat models only and hides image/video/audio/
embedding/decision models. With no query, the proxy asks
each upstream for the default list plus
`?output_modalities=image|audio|video|embedding|decisions`,
dedupes by id, and annotates each entry with
`raxor_output_modalities` (loaded/status metadata merged).
A modality list identical to the default list is treated
as "filter unsupported upstream" and not annotated, so
generic OpenAI servers that ignore the query don't get
false modality claims. Media models are addressed by
`model: "default"` (upstream's loaded/default for that
endpoint) or the exact id from discovery. Routes are an
allowlist — there is no generic `/v1/*` passthrough, and
Unsloth's internal JWT `/api/*` inventory is never proxied
(sk-key `/v1` surface only).

Upstreams:

- `--llm-url URL` / `RAXOR_LLM_PROXY_URL`: default
  upstream. In `--proxy` mode with nothing configured it
  defaults to `http://127.0.0.1:8888` (Unsloth). The URL
  may be the server root or its `/v1` base.
- `--llm name=url` (repeatable) /
  `RAXOR_LLM_PROXY_ROUTES` (`name=url` per line): named
  upstreams routed by model prefix — `"model":
  "ollama/llama3"` goes to the `ollama` upstream as
  `llama3` (also for the multipart `model` field).
  Unprefixed models, including slashy ids like
  `unsloth/Qwen4-35B-A3B-GGUF`, go to the default upstream
  unchanged. Named routes alone (no `--llm-url`) means no
  implicit default: unprefixed models are a 400.
- Upstream key: `--llm-key env:UNSLOTH_TOKEN` (preferred;
  literal token accepted, named routes
  `--llm-key name=env:VAR`, missing env var warns at
  startup naming the variable) or `RAXOR_LLM_PROXY_KEY`
  env (flag wins; for Unsloth both carry `$UNSLOTH_TOKEN`
  — Unsloth :8888 returns 401
  `Not authenticated` without a Bearer token, even on
  localhost; direct-LLM profiles to Unsloth use
  `env:UNSLOTH_TOKEN`, media handlers `UNSLOTH_API_KEY`) /
  `RAXOR_LLM_PROXY_KEY_<NAME>` (named, upper-snake) in the
  server environment. The caller's RAXOR key is **never**
  forwarded upstream and upstream keys are never logged;
  credentials embedded in an upstream URL are rejected.


Cloud LLM upstreams (e.g. Muse / Meta Model API): there is
no Muse model API endpoint or key inside a Muse VM, so
RAXOR cannot proxy Muse Spark/Wonder from the VM itself —
agent extraction/review in the VM is file-based subagent
work, not an OpenAI-compatible upstream. With a Meta
Model API key (dev.meta.ai, stored via Secure Vault /
server env, never chat), any OpenAI-compatible endpoint
works through the generic named route, no code change:

```bash
export META_API_KEY=...   # from Secure Vault / env only
raxor-server --proxy --llm muse=https://<meta-api-endpoint> --llm-key muse=env:META_API_KEY
# caller: {"model": "muse/<model-id>", ...} with RAXOR key only
```

Verify the endpoint is OpenAI-compatible (`/v1/models`,
`/v1/chat/completions`) before relying on it; do not
point this at a non-API web surface.

Model-switch guard (default on): Unsloth-style servers
load a model on request, so a request naming a different
model may evict/interrupt work still running on the
loaded one. Per upstream (keyed by base URL; routes to
the same server share one guard) the proxy tracks
in-flight requests by model — same model concurrent,
different model queues until the in-flight batch drains,
strict FIFO by model batch (once a different model
queues, later requests queue behind it even if they match
the active model: no starvation, no switch under load).
The model is the JSON/multipart `model` field after
route-prefix stripping; absent/`"default"` is scoped per
endpoint (`default@chat/completions`,
`default@embeddings`, `default@audio/speech`, …) because
each modality's default is a different physical model —
so sequential phases (chat/embed → TTS → ASR →
image/video) serialise automatically, while repeats of
one phase overlap. Note `"default"` vs the exact id of
the same loaded model are different guard identities and
queue against each other; use one spelling consistently.
A permit is held until the response stream ends
(streaming chat included; client disconnect releases).
Async video create converts its permit into a lease held
until a poll reports `completed`/`failed` (or
cancelled), the content download finishes, the job is
deleted, or the lease expires; a failed/premature content
probe does not release it. `GET /v1/models[/{id}]` and
video poll/content/delete never queue — they load no
model, and poll is how a lease releases. Config (server
env, read per request):
`RAXOR_LLM_PROXY_MODEL_GUARD=queue|off` (default
`queue`; unknown values warn and stay `queue`),
`RAXOR_LLM_PROXY_MODEL_GUARD_TIMEOUT_SECS` (default 600;
on expiry an honest OpenAI-style `503`
`error.code: llm_proxy_model_guard_timeout` with
`Retry-After: 30`, never a silent model switch),
`RAXOR_LLM_PROXY_MODEL_GUARD_VIDEO_LEASE_SECS` (default
1800). Set `=off` only for upstreams that switch models
safely under load (e.g. a hosted API). The guard only
coordinates requests through this proxy instance: direct
localhost calls to Unsloth, or a second proxy instance,
bypass it.

Semantics / limits:

- Status and end-to-end headers preserved; hop-by-hop
  headers stripped; redirects not followed (3xx passes
  through). Request headers forwarded are an allowlist
  (content-type, accept, idempotency-key, openai-beta,
  x-request-id) — cookies/host/RAXOR auth never leak.
- Request body cap 64 MiB, 256 MiB for
  `videos`/`images`/`audio` uploads
  (`RAXOR_LLM_PROXY_MAX_BODY_BYTES` may lower it) → `413`.
  Bodies are buffered, not streamed, hence the bound. Connect timeout 10s
  (`RAXOR_LLM_PROXY_CONNECT_TIMEOUT_SECS`); response-header
  and stream-idle timeout 300s
  (`RAXOR_LLM_PROXY_READ_TIMEOUT_SECS`), no total cap on a
  stream that keeps producing.
- Upstream down/timeout is an honest `502` OpenAI-style
  JSON error (`error.code: llm_proxy_upstream_down`),
  never a fake success. `GET /v1/models` with some
  upstreams down returns the partial list plus an
  `x-raxor-llm-proxy-errors` count header; all down is 502.
- Consuming from a remote RAXOR: direct-LLM profile base
  URL `https://<assigned>.ngrok-free.app/v1` with the
  RAXOR key as its API-key env ref; media handlers point
  `UNSLOTH_BASE_URL` at the tunnel root. Same key gates
  ACP + models — anyone with it can drive both.

Verified (VM, stub upstream): model-switch guard
(different-model queued sequential upstream order,
same-model parallel overlap, guard-off parallel, strict
FIFO batch, wait-timeout 503, streaming hold to stream
end, default-per-modality queueing, multipart model
queueing, video lease held across create and released by
terminal poll / content download / lease expiry);
modality discovery
merge/dedupe/annotate + explicit filter passthrough,
model detail (encoded slashy id, named-route strip),
chat non-stream + SSE, embeddings, speech/generate
binary, transcription multipart, images, video
create/poll/content/delete, unknown-route 404, named-route
prefix strip, auth 401, proxy-off 404, body-cap 413,
upstream down 502; plus live server + direct-LLM profile
through the proxy. Tunnel probe 2027-01-01 against the
owner's then-current proxy build: `output_modalities`
was ignored and `GET /v1/models/{id}` 404 — both fixed
here, needs owner pull/rebuild of the proxy side before
the tunnel reflects it. Real Unsloth media generation on
the owner Mac and ngrok SSE are owner-side evidence, not
claimed here. Whether Unsloth actually interrupts
in-flight work on a model switch is likewise unproven —
the guard is precautionary and makes the switch wait
regardless.
