# raxor-server container (serverless/container parity,
# docs/SERVERLESS.md). UI deploys separately (Vercel static).
FROM rust:1.100-slim AS build
WORKDIR /src
COPY . .
RUN cargo build --release -p raxor-server -p raxor-fake-agent
FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates git python3 && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/raxor-server /usr/local/bin/
COPY --from=build /src/target/release/raxor-fake-agent /usr/local/bin/
ENV RAXOR_SERVERLESS=1 PORT=8787 RAXOR_LAKE_DIR=/tmp/raxor-lake
EXPOSE 8787
CMD ["raxor-server"]
