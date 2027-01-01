# syntax=docker/dockerfile:1
# wrapt-server, wrapt-worker and wrapt-collect (the ingestion edge) for the Compose `app` profile (plan D18).
# Development image: no secrets; every credential arrives through the environment.

FROM rust:1.99-slim-bookworm AS builder
ENV SQLX_OFFLINE=true CARGO_TERM_COLOR=never
WORKDIR /src
RUN apt-get update \
    && apt-get install -y --no-install-recommends pkg-config libssl-dev build-essential \
        libclang-dev \
    && rm -rf /var/lib/apt/lists/*
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/target \
    cargo build --locked --release -p wrapt-server -p wrapt-worker -p wrapt-collect \
    && mkdir -p /out \
    && cp target/release/wrapt-server target/release/wrapt-worker target/release/wrapt-collect /out/

FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl git openssh-client \
    && rm -rf /var/lib/apt/lists/* \
    && command -v git ssh-keygen \
    && useradd --system --uid 10001 --home-dir /app --shell /usr/sbin/nologin wrapt \
    && install -d -o 10001 -g 10001 /var/lib/wrapt/plugins
WORKDIR /app
COPY --from=builder /out/wrapt-server /out/wrapt-worker /out/wrapt-collect /usr/local/bin/
COPY config/ /app/config/
ENV WRAPT_CONFIG_DIR=/app/config WRAPT_PLUGINS_STORE_DIR=/var/lib/wrapt/plugins
USER wrapt
EXPOSE 8080
CMD ["wrapt-server", "serve"]
