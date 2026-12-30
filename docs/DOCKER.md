# RAXOR container + Android thin client

Decision (2026-12-30): after Vercel serverless verification,
the primary self-host shape is one Docker container
(raxor-server + workflow engine + built UI, same origin)
deployed to a PaaS, with **Postgres as the default DB**, and
the Tauri Android APK as a thin client connecting to it.

## Container

- `Dockerfile`: node stage builds UI (`apps/raxor-ui/dist`),
  rust stage builds `raxor-server` + fake agent, runtime is
  debian-slim, non-root, `RAXOR_CONTAINER=1`,
  `RAXOR_UI_DIR=/app/ui`, lake on `/data/lake` volume.
- Server serves UI same-origin when `RAXOR_UI_DIR` is set;
  API stays authenticated, unknown `/api/*` 404s as JSON.
- DB default: `DATABASE_URL` or `POSTGRES_URL` if injected
  (PaaS/marketplace), else container/serverless mode defaults
  to `postgres://raxor:raxor@postgres:5432/raxor` (compose
  service). SQLite is only the zero-config local-dev default.
  Migrations are idempotent + advisory-locked, so concurrent
  PaaS instances cold-start safely.
- Auth: set `RAXOR_API_KEYS=bootstrap:<sha256hex>:read+run+approve+admin`
  (hash only in env; rotation upserts on startup), or read the
  first-run key from `/data/lake/bootstrap-api-key.txt`.
- PaaS: deploy `ghcr.io/haymant/raxor:latest`, attach managed
  Postgres, set `DATABASE_URL`, expose `$PORT` (default 8787).
  Optional: `RAXOR_SERVER_PUBLIC_ORIGIN`, LLM profile secret
  refs, `RAXOR_REMOTE_ACP_URL` for remote ACP agents. Local
  stdio ACP agents do not exist in the container; use
  direct-LLM / workflow / remote-ACP profiles.

## Compose (local / VPS)

```sh
docker compose up --build   # postgres:17 + raxor on :8787
```

## CI

- `.github/workflows/docker.yml`: main/tag pushes publish
  GHCR image (`:latest`, `:sha-<short>`, semver on tags) and
  smoke-test it against a real Postgres (health + UI shell).
- `.github/workflows/android.yml`: dispatch with optional
  `server_url` (baked as `VITE_RAXOR_SERVER` default; user can
  still change it on the connect screen), `tag=vX.Y.Z` to
  attach split-per-ABI APKs to that GitHub release,
  `publish=true` to publish the draft. Disposable CI signing
  key: sideload/preview only, not Play signing.

## Android flow

Install APK -> connect screen defaults to baked PaaS URL (or
enter it) -> paste API key -> chat/workflow against container.
