# syntax=docker/dockerfile:1.7

# Quarry ships as one image: the API, the agent and the web bundle in a single
# process on a single port. An on-premise install should not need a reverse
# proxy, a second container and a CORS policy to show a login page.

# ---------------------------------------------------------------- web build
FROM node:24-bookworm-slim AS web
WORKDIR /web
RUN corepack enable
# Lockfile first: the dependency layer is cached unless the lockfile moves.
COPY web/package.json web/pnpm-lock.yaml web/pnpm-workspace.yaml ./
RUN pnpm install --frozen-lockfile
COPY web/ ./
# The fonts are committed, so this build needs no network of its own.
RUN pnpm build

# --------------------------------------------------------------- rust build
FROM rust:1.100.1-bookworm AS chef
WORKDIR /src

# DuckDB is built from source (bundled); it needs a C++ toolchain.
RUN apt-get update \
 && apt-get install -y --no-install-recommends build-essential cmake pkg-config \
 && rm -rf /var/lib/apt/lists/*
RUN cargo install cargo-chef --locked --version ^0.1

# The manifests used to be copied first "so the dependency build is cached",
# with the whole source copied on the next line and no dependency build
# between them. Nothing was cached: every source edit rebuilt all 377 crates,
# DuckDB's C++ included. The BuildKit cache mounts that were meant to cover
# it are local to a builder and are not carried by `type=gha`, so in CI they
# were empty on every run.
#
# cargo-chef makes the dependency build a real layer, which the registry and
# the Actions cache can both carry. It is rebuilt when Cargo.lock changes and
# not when a line of Quarry changes.
FROM chef AS planner
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY crates/ crates/
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS build
COPY --from=planner /src/recipe.json recipe.json
RUN cargo chef cook --release --recipe-path recipe.json

COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY crates/ crates/
COPY migrations/ migrations/
RUN cargo build --release --bin quarry-server --bin quarry-mcp \
 && cp target/release/quarry-server target/release/quarry-mcp /usr/local/bin/

# ------------------------------------------------------------------ runtime
FROM debian:bookworm-slim AS runtime

RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl \
 && rm -rf /var/lib/apt/lists/*

# Not root. A data agent holding database credentials is exactly the process
# that should not be able to write to its own binary.
RUN useradd --system --uid 10001 --create-home --shell /usr/sbin/nologin quarry

WORKDIR /app
COPY --from=build /usr/local/bin/quarry-server /usr/local/bin/quarry-mcp /usr/local/bin/
COPY --from=web /web/dist /app/web/dist
COPY migrations/ /app/migrations/
COPY config.example.yaml /app/config.yaml

USER quarry
ENV QUARRY_BIND=0.0.0.0:8080 \
    QUARRY_WEB_DIR=/app/web/dist \
    QUARRY_LOG=info
EXPOSE 8080

# Checks the database too, not just the process: a server that cannot reach
# Postgres is not healthy, and an orchestrator should not send it traffic.
HEALTHCHECK --interval=30s --timeout=5s --start-period=40s --retries=3 \
  CMD curl -fsS http://127.0.0.1:8080/health | grep -q '"database":"ok"' || exit 1

ENTRYPOINT ["quarry-server"]
