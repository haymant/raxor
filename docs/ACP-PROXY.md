# ACP proxy mode

RAXOR as an ACP gateway: OpenCode/Copilot only speak ACP
over stdio, so other apps cannot reach them over HTTP.
RAXOR already spawns those agents and speaks ndJSON
JSON-RPC to them; the proxy is a thin HTTP transport over
that handle, exposing every registered ACP agent to other
apps with RAXOR API-key auth in front.

## Enable

```bash
raxor-server --proxy --port 8787              # all presets + registered agents, custom port
raxor-server --proxy --copilot --opencode     # only these presets
# env equivalent: RAXOR_ACP_PROXY=1 RAXOR_PROXY_AGENTS=copilot,opencode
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

Without `--proxy`, `/acp/v1/*` returns 404.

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
