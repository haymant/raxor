# RAXOR container: raxor-server + workflow engine + built UI,
# same origin. Postgres is the default DB (docs/DOCKER.md):
# compose provides it, PaaS injects DATABASE_URL/POSTGRES_URL.
FROM node:24-slim AS ui
WORKDIR /src
RUN corepack enable
COPY . .
RUN pnpm install --frozen-lockfile \
 && pnpm --filter @raxor.ai/react build \
 && pnpm --filter @raxor.ai/ui build \
 && VITE_RAXOR_SERVER= pnpm --filter @raxor/ui-app build

FROM rust:1.100-slim AS build
WORKDIR /src
COPY . .
# Embed the built UI into the single binary (build.rs walks
# apps/raxor-ui/dist); RAXOR_UI_DIR below stays a runtime override.
COPY --from=ui /src/apps/raxor-ui/dist/ apps/raxor-ui/dist/
RUN cargo build --release -p raxor-server -p raxor-fake-agent

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates git python3 curl && rm -rf /var/lib/apt/lists/* \
 && useradd --create-home --uid 10001 raxor \
 && mkdir -p /data/lake /app/ui && chown -R raxor /data /app
COPY --from=build /src/target/release/raxor-server /usr/local/bin/
COPY --from=build /src/target/release/raxor-fake-agent /usr/local/bin/
COPY --from=ui --chown=raxor /src/apps/raxor-ui/dist/ /app/ui/
COPY examples/rsi-knowledge/ /app/rsi-knowledge/
USER raxor
ENV RAXOR_CONTAINER=1 \
    RAXOR_UI_DIR=/app/ui \
    RAXOR_LAKE_DIR=/data/lake \
    RAXOR_RSI_KNOWLEDGE_DIR=/app/rsi-knowledge \
    PORT=8787
# DATABASE_URL unset -> postgres://raxor:raxor@postgres:5432/raxor
# (compose default). PaaS: set DATABASE_URL to managed Postgres.
EXPOSE 8787
HEALTHCHECK --interval=30s --timeout=5s --start-period=20s \
  CMD curl -fsS "http://127.0.0.1:${PORT}/api/v1/health" || exit 1
CMD ["raxor-server"]
