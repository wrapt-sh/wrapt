# syntax=docker/dockerfile:1
# wrapt-egress: the sandbox egress tier (ADR-0055, ADR-0092; AG3 plan G3). Development image,
# linux/arm64 friendly: no secrets; the service-account token and the other settings arrive
# through WRAPT__EGRESS__* environment variables (see crates/sandbox/egress/config/default.toml).
#
#   docker build -f dev/egress.Dockerfile -t wrapt-egress:dev .

FROM rust:1.99-slim-bookworm AS builder
ENV CARGO_TERM_COLOR=never
WORKDIR /src
RUN apt-get update \
    && apt-get install -y --no-install-recommends pkg-config build-essential \
    && rm -rf /var/lib/apt/lists/*
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/target \
    cargo build --locked --release -p wrapt-egress \
    && mkdir -p /out \
    && cp target/release/wrapt-egress /out/

FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --home-dir /app --shell /usr/sbin/nologin wrapt
WORKDIR /app
COPY --from=builder /out/wrapt-egress /usr/local/bin/wrapt-egress
COPY crates/sandbox/egress/config/ /app/config/
ENV WRAPT_CONFIG_DIR=/app/config
# The injecting routes listen on port 80 by default; a non-root process needs the privilege to
# bind it, so the image moves them to 8080 and the container maps them (override with
# WRAPT__EGRESS__INJECT_LISTEN).
ENV WRAPT__EGRESS__INJECT_LISTEN=0.0.0.0:8080
USER wrapt
EXPOSE 3128 8080
CMD ["wrapt-egress"]
