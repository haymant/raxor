# RAXOR Setup

## TL;DR — zero-effort local setup

You need: git, Node 24 + pnpm, Rust (pinned by
`rust-toolchain.toml`), and any OpenAI-compatible endpoint
(local model, OpenAI, OpenRouter, …) or an ACP agent
(Copilot CLI / OpenCode) installed.

```bash
git clone https://github.com/haymant/raxor.git
cd raxor
pnpm install
pnpm dev:server   # terminal 1: raxor-server on 127.0.0.1:8787, SQLite
pnpm dev          # terminal 2: UI on http://localhost:5173
```

Open the UI, connect to `http://127.0.0.1:8787` with the
bootstrap API key from `.raxor-lake/bootstrap-api-key.txt`,
then create a profile pointing at your endpoint
(§1) or pick a seeded ACP profile. That is the whole
zero-effort path: SQLite DB, no Docker, no cloud.

Everything below is optional scale-out: host your own AI
services and expose them (§1), move to Postgres (§2),
deploy the server (§3), install the app (§4).

---

## 1. AI service setup for RAXOR

Skip this section if you already have an OpenAI-compatible
API endpoint (hosted or local) or ACP agents installed.
RAXOR profiles come in three executor kinds:

| Kind | What it talks to | Use when |
|---|---|---|
| `llm` | OpenAI-compatible `POST {base_url}/chat/completions` | local model (Unsloth/oMLX/Ollama/LM Studio) or hosted API |
| `acp` | ACP agent process (`copilot --acp`, `opencode acp`) | you want the agent's own tools/session |
| `workflow` | RAXOR Petri workflow template | deterministic pipelines |

### 1a. Host a local model (Unsloth / oMLX / Ollama)

Any server exposing `/v1/chat/completions` + `/v1/models`
works. Examples:

```bash
# Unsloth Studio / llama.cpp-style server (OpenAI-compatible)
# serve your GGUF, e.g. unsloth/Qwen4-35B-A3B-GGUF, on :8888
curl http://127.0.0.1:8888/v1/models   # verify before wiring RAXOR

# oMLX on Apple Silicon (see docs/LOCAL-MODEL-GUIDE.md)
omlx serve --port 8080 --model-dir ~/.cache/huggingface/hub \
  --memory-guard safe --memory-guard-gb 25

# Ollama
ollama serve   # :11434, OpenAI-compatible at /v1
```

Then in RAXOR: **Agent dialog → New profile → executor
`llm`**, set `llm_preset` (label only), `llm_base_url`
(e.g. `http://127.0.0.1:8888/v1` — `/v1` is never invented,
credentials never embedded in the URL), `llm_model` (exact
id from `/v1/models`), and if the endpoint needs a key,
`llm_api_key_secret_ref: env:NAME` naming an env var in the
**raxor-server** process environment. The key itself is
never stored in the DB or returned by the API. Extra
headers (e.g. tunnel auth) go in `llm_headers_json`, values
may be `env:NAME` secret refs.

Local-model harness adaptations (compaction trigger,
tool-result caps, digest cache) apply only to local
profiles; cloud profiles are never capped. See
`docs/LOCAL-MODEL-GUIDE.md` and `docs/LLM-PROVIDERS.md`.

### 1b. Host OpenCode ACP

```bash
# install OpenCode, log in once
opencode auth login
opencode acp   # ACP stdio agent; RAXOR spawns it per session
```

RAXOR seeds an `opencode` agent (`opencode acp`); create a
profile with executor `acp` and that agent. The workspace
binding supplies the session cwd.

### 1c. Host Copilot ACP

```bash
# install GitHub Copilot CLI, log in once
copilot        # interactive login
copilot --acp --stdio
```

RAXOR seeds a `copilot` agent (`copilot --acp --stdio`);
same profile step as OpenCode. ACP agents keep context in
their own session — RAXOR seeds conversation history into a
fresh session when you switch profiles mid-chat.

> **Auto profile mode:** give profiles `icon`, `auto_role`
> (`planner|coder|reviewer|any`) and `strength` (1–5), then
> select **✨ Auto** in the composer pill. Planning routes
> to your strongest planner, coding to the weakest adequate
> coder (local model first), repeated failures/corrections
> escalate. Manual selection always overrides Auto.
> See `docs/AUTO-PROFILE.md`.

### 1d. Expose local services with Cloudflare Tunnel

Needed when RAXOR server runs elsewhere (PaaS/Vercel/phone
via a deployed server) but your model/agents run at home.
One free Cloudflare account + one tunnel can expose many
local services as subdomains — no port forwarding, no
public IP.

1. Go to https://dash.cloudflare.com → **Zero Trust →
   Networks → Tunnels → Create a tunnel** (Cloudflared
   connector). Name it e.g. `raxor-home`. Copy the install
   token it shows.
2. On the machine hosting the services:

   ```bash
   brew install cloudflared
   sudo cloudflared service install <TOKEN-FROM-DASHBOARD>
   ```

   This installs cloudflared as a system service using a
   remotely-managed tunnel; routes are configured in the
   dashboard, not a local YAML.
3. In the tunnel's **Public Hostnames** tab, add one route
   per local service (your domain must be on Cloudflare DNS;
   a free plan is fine):

   | Public hostname | Service |
   |---|---|
   | `qwen.example.com` | `http://localhost:8888` |
   | `opencode.example.com` | `http://localhost:4096` (if serving HTTP) |
   | `raxor.example.com` | `http://localhost:8787` (optional: expose RAXOR itself) |

4. Verify from outside: `curl https://qwen.example.com/v1/models`.
5. Point the RAXOR profile at the public URL:
   `llm_base_url: https://qwen.example.com/v1`, key via
   `env:` secret ref as in §1a.

Security notes:

- A tunnel hostname is public internet. Put **Cloudflare
  Access** (Zero Trust → Access → Applications) in front of
  each hostname, or require the endpoint's own API key —
  never expose an unauthenticated model/agent endpoint.
- ACP agents are stdio processes, not HTTP services; they
  are not tunnelled directly. Run ACP profiles on the same
  host as raxor-server, or use a remote-ACP bridge
  (`RAXOR_REMOTE_ACP_URL`) you control. The tunnel pattern
  above is primarily for OpenAI-compatible LLM endpoints
  (and optionally RAXOR's own HTTP API).
- Quick tunnels (`cloudflared tunnel --url http://localhost:8888`)
  need no account but get a random `*.trycloudflare.com`
  URL that changes every restart — fine for a smoke test,
  not for a saved profile.

---

## 2. Database setup

Optional for zero-effort local dev: SQLite under
`.raxor-lake/raxor.db` is the default and needs no setup.

Postgres is the default for container/serverless
deployments and is required for multi-instance use.
Migrations run automatically on server startup
(idempotent + advisory-locked, so concurrent instances are
safe). The server reads `DATABASE_URL`, falling back to
`POSTGRES_URL` (marketplace-injected).

### 2a. Supabase (cloud)

1. Create a Supabase project (or install Supabase from the
   Vercel Marketplace and connect it to your project — it
   injects `POSTGRES_URL` etc. automatically).
2. Copy the **pooler** connection string
   (`postgres://postgres.<ref>:<password>@<host>:6543/postgres`)
   for serverless, direct `:5432` for a long-lived container.
3. Set it as `DATABASE_URL` on the RAXOR service and
   restart/redeploy. Verify: authenticated
   `GET /api/v1/server-info` reports
   `"database_kind": "postgres"`.

### 2b. Any other Postgres

Neon, RDS, a docker `postgres:17`, your own cluster — same
contract: set `DATABASE_URL=postgres://user:pass@host:5432/dbname`.
With `docker compose` (§3b) Postgres is already wired as
the `postgres` service; no manual step.

---

## 3. RAXOR service setup

### 3a. Zero-effort local dev (SQLite)

```bash
git clone https://github.com/haymant/raxor.git && cd raxor
pnpm install
pnpm dev:server   # cargo run -p raxor-server, 127.0.0.1:8787
pnpm dev          # UI dev server, localhost:5173
```

Bootstrap key: `.raxor-lake/bootstrap-api-key.txt`
(first run). Useful env: `RAXOR_BIND`, `RAXOR_LAKE_DIR`,
`DATABASE_URL` (switch to Postgres), `RAXOR_API_KEYS`
(`bootstrap:<sha256hex>:read+run+approve+admin`, hash only).

### 3b. Docker / PaaS (Coolify etc.)

One image — server + workflow engine + built UI same-origin,
Postgres default DB:

```bash
docker compose up --build        # local/VPS: postgres + raxor :8787
# or pull the published image:
docker pull ghcr.io/haymant/raxor:latest
```

On a PaaS like **Coolify**: create a Docker-image service
from `ghcr.io/haymant/raxor:latest`, attach a Postgres
database, set `DATABASE_URL`, `RAXOR_API_KEYS` (hash form
above), optionally `RAXOR_SERVER_PUBLIC_ORIGIN=https://<your-domain>`
and a volume at `/data/lake`. Expose `$PORT` (default
8787); health check `/api/v1/health`. Point LLM profiles
at your tunnelled home endpoint (§1d) or a hosted API.
Local stdio ACP agents don't exist in the container — use
`llm` / `workflow` / remote-ACP profiles there.
Detail: `docs/DOCKER.md`.

### 3c. Vercel (serverless)

Same Rust Axum router as a Vercel Function + static UI,
Postgres state (Supabase via Marketplace). Connect the
repo, set framework preset **axum**, env
`RAXOR_SERVERLESS=1`, `VITE_RAXOR_SERVER=https://<deployment>`,
`RAXOR_API_KEYS` (hash form), and connect Supabase so
`POSTGRES_URL` is injected. Note Vercel SSO protection
blocks non-browser clients (including the Android app)
until disabled or a custom domain is used.
Detail: `docs/SERVERLESS.md`.

---

## 4. RAXOR UI setup

### 4a. Android / desktop app (Tauri)

Android APKs are built by GitHub Actions
(`.github/workflows/android.yml`): dispatch with an
optional `server_url` baked in as the default, or
`tag=vX.Y.Z` to attach split-per-ABI APKs to a release.
Install the `arm64` APK on most phones (sideload; CI
signing key is preview-only, not Play signing). Desktop
app releases come later; until then use §4b.
The app is a thin client — all state lives on the server
you connect to.

### 4b. Web UI from source

```bash
pnpm dev   # http://localhost:5173, hot reload
```

Or just open your deployed container/Vercel URL — the UI
is served same-origin there, nothing to install.

### 4c. Connect to the RAXOR ACP service

1. Open the app/UI. The connection dialog asks for
   **Server URL** and **API key**.
2. Server URL: `http://127.0.0.1:8787` local dev, or your
   PaaS/Vercel/tunnel URL.
3. API key: the bootstrap token whose SHA-256 you put in
   `RAXOR_API_KEYS`, or `.raxor-lake/bootstrap-api-key.txt`
   for local dev. "Remember connection" keeps it in browser
   local storage; uncheck on shared machines.
4. Pick a profile in the composer pill — a local-model
   `llm` profile for coding, Copilot/OpenCode ACP for
   planning, or **✨ Auto** to let RAXOR route per task.
5. Bind a workspace (folder on the server host) for
   file/tool access; approvals gate mutating/shell calls.

Troubleshooting: `401` = wrong key or hash mismatch;
connection refused = server not running / wrong URL;
Vercel "Protected by Vercel Authentication" = SSO still on
(§3c); model errors = check `curl {llm_base_url}/models`
from the server host first.
