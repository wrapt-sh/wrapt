# syntax=docker/dockerfile:1
# Production images (ADR-0093). Two targets:
#   harness      harness-server, harness-worker, harness-collect and harness-sandbox (the thread
#                control plane), the `wrapt` program (the paired-machine install runs it from the
#                pinned image, OV4g2 D10), config/, ffmpeg and the SDK dist/ folders that collect serves.
#                Runs as uid 10001.
#                Also the table that gives the country of a visitor's address (country-table below).
#   harness-web  the built SPA only, FROM scratch. nginx mounts it as a Kubernetes image volume.
#
# CI pushes with a registry cache (mode=max), which does not carry BuildKit cache mounts. So the
# Rust dependencies are a cargo-chef layer and the pnpm store is a `pnpm fetch` layer; neither
# uses a cache mount.
#
#   docker buildx build -f images/harness/Dockerfile --target harness \
#     --build-arg COUNTRY_TABLE_MONTH=$(date -u +%Y-%m) .
#   docker buildx build -f images/harness/Dockerfile --target harness-web .

ARG RUST_IMAGE=rust:1.99-slim-trixie@sha256:b8e062b1c3a80183df83d9ba187cadd2b5ab84bc78d453dbfeb2fccd5f982247
ARG NODE_IMAGE=node:24.22.2-trixie-slim@sha256:54f84b4cf8432b21aaffd5d3ce8d41e12cea0d10d33c09d2f3c9879d49d6b446
# Same base and ffmpeg pin as images/media; move both together.
ARG RUNTIME_IMAGE=debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979

FROM ${RUST_IMAGE} AS chef
ENV SQLX_OFFLINE=true CARGO_TERM_COLOR=never
RUN apt-get update \
 && apt-get install --yes --no-install-recommends pkg-config libssl-dev build-essential \
 && rm -rf /var/lib/apt/lists/* \
 && cargo install --locked cargo-chef --version 0.1.78
WORKDIR /src

FROM chef AS rust-planner
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY .cargo/ .cargo/
COPY .config/ .config/
COPY crates/ crates/
COPY seed-packs/ seed-packs/
COPY fixtures/people.json fixtures/people.json
COPY xtask/ xtask/
COPY sdks/plugin-sdk/ sdks/plugin-sdk/
COPY sdks/runner-api/ sdks/runner-api/
COPY sdks/runner-sdk/ sdks/runner-sdk/
COPY workspace-hack/ workspace-hack/
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS rust-build
COPY --from=rust-planner /src/recipe.json recipe.json
RUN cargo chef cook --release --locked --recipe-path recipe.json \
    -p wrapt-server -p wrapt-worker -p wrapt-collect -p wrapt-sandbox -p wrapt-cli
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY .cargo/ .cargo/
COPY .config/ .config/
COPY crates/ crates/
COPY seed-packs/ seed-packs/
COPY fixtures/people.json fixtures/people.json
# `wrapt` embeds the self-host Compose file and its example (include_str!).
COPY compose.selfhost.yaml .env.selfhost.example ./
COPY xtask/ xtask/
COPY sdks/plugin-sdk/ sdks/plugin-sdk/
COPY sdks/runner-api/ sdks/runner-api/
COPY sdks/runner-sdk/ sdks/runner-sdk/
COPY workspace-hack/ workspace-hack/
# The `wrapt` in the image starts servers of its own version, so a release build tells it which one.
ARG HARNESS_RELEASE=dev
RUN if [ "$HARNESS_RELEASE" != "dev" ]; then export WRAPT_RELEASE="$HARNESS_RELEASE"; fi \
 && cargo build --release --locked -p wrapt-server -p wrapt-worker -p wrapt-collect -p wrapt-sandbox -p wrapt-cli \
 && mkdir -p /out \
 && cp target/release/wrapt-server target/release/wrapt-worker target/release/wrapt-collect \
    target/release/wrapt-sandbox target/release/wrapt /out/ \
 && for b in server worker collect sandbox; do ln -s "wrapt-$b" "/out/harness-$b"; ln -s "wrapt-$b" "/out/workplace-$b"; done

# JS output is architecture-independent, so this stage runs natively on the build host.
FROM --platform=$BUILDPLATFORM ${NODE_IMAGE} AS js
ENV COREPACK_ENABLE_DOWNLOAD_PROMPT=0 CI=true
WORKDIR /src
COPY package.json pnpm-lock.yaml pnpm-workspace.yaml ./
RUN corepack enable && pnpm fetch --frozen-lockfile
COPY tsconfig.json ./
COPY apps/ apps/
COPY packages/ packages/
COPY sdks/ sdks/
RUN pnpm install --offline --frozen-lockfile

FROM js AS sdk-build
RUN pnpm --filter @wrapt/analytics-web --filter @wrapt/flags-web build

FROM js AS web-build
ARG HARNESS_RELEASE=dev
RUN HARNESS_RELEASE=${HARNESS_RELEASE} pnpm --filter 'web...' build

# The country table (ADR-0133), the same for every architecture. Docker keeps a layer until one of
# its arguments changes, so the month is an argument: a build that names the month renews the table
# with it, and a build that does not may keep an old one. A release also fetches its own.
FROM --platform=$BUILDPLATFORM ${RUNTIME_IMAGE} AS country-table
RUN apt-get update \
 && apt-get install --yes --no-install-recommends ca-certificates curl mmdb-bin \
 && rm -rf /var/lib/apt/lists/*
COPY images/harness/country-table.sh /usr/local/bin/
ARG COUNTRY_TABLE_MONTH=
ARG HARNESS_RELEASE=dev
RUN COUNTRY_TABLE_MONTH="$COUNTRY_TABLE_MONTH" HARNESS_RELEASE="$HARNESS_RELEASE" sh /usr/local/bin/country-table.sh /out

FROM scratch AS harness-web
LABEL org.opencontainers.image.licenses="Apache-2.0"
COPY --from=web-build /src/apps/web/dist/ /
COPY LICENSE NOTICE /licenses/

FROM ${RUNTIME_IMAGE} AS harness
LABEL org.opencontainers.image.licenses="Apache-2.0"
# postgresql-client-17 (pg_dump and pg_restore at /usr/lib/postgresql/17/bin, [relocation] pg_bin_dir)
# serves the move bundle (OV4f); the same major version as the Compose file's Postgres 17.
RUN apt-get update \
 && apt-get install --yes --no-install-recommends ca-certificates ffmpeg=7:7.1.6-0+deb13u1 git openssh-client postgresql-client-17=17.12-0+deb13u1 \
 && rm -rf /var/lib/apt/lists/* \
 && command -v git ssh-keygen \
 && test -x /usr/lib/postgresql/17/bin/pg_dump -a -x /usr/lib/postgresql/17/bin/pg_restore \
 && groupadd --system --gid 10001 harness \
 && useradd --system --uid 10001 --gid 10001 --home-dir /app --shell /usr/sbin/nologin harness \
 && install -d -o 10001 -g 10001 /var/lib/workplace/plugins
WORKDIR /app
COPY --from=rust-build /out/ /usr/local/bin/
COPY config/ /app/config/
# A release build (OS3a) stamps its version into the runtime config, so /api/v1/version reports it.
# The default `dev` leaves the file as it is.
ARG HARNESS_RELEASE=dev
RUN if [ "$HARNESS_RELEASE" != "dev" ]; then \
      sed -i "s/^version = \"dev\"\$/version = \"$HARNESS_RELEASE\"/" /app/config/default.toml \
      && grep -q "^version = \"$HARNESS_RELEASE\"\$" /app/config/default.toml; \
    fi
COPY --from=sdk-build /src/sdks/analytics-web/dist/ /app/sdks/analytics-web/dist/
COPY --from=sdk-build /src/sdks/flags-web/dist/ /app/sdks/flags-web/dist/
# Without a table the folder is empty; the server then starts all the same and knows no countries.
COPY --from=country-table /out/ /app/geo/
ENV HARNESS_CONFIG_DIR=/app/config WORKPLACE_PLUGINS_STORE_DIR=/var/lib/workplace/plugins \
    WRAPT__ANALYTICS__COLLECTOR__COUNTRY_DB=/app/geo/country.mmdb
# Notices, inventory and source notice (OS1c-3, ADR-0114). Additive: root-owned, read-only for the app user.
COPY --chmod=0644 LICENSE /usr/share/doc/workplace/
COPY --chmod=0644 NOTICE /usr/share/doc/workplace/
COPY --chmod=0644 THIRD_PARTY_NOTICES.md /usr/share/doc/workplace/
COPY --chmod=0644 crates/apps/server/THIRD_PARTY_NOTICES.md /usr/share/doc/workplace/notices/server.md
COPY --chmod=0644 crates/apps/worker/THIRD_PARTY_NOTICES.md /usr/share/doc/workplace/notices/worker.md
COPY --chmod=0644 crates/apps/collect/THIRD_PARTY_NOTICES.md /usr/share/doc/workplace/notices/collect.md
COPY --chmod=0644 crates/sandbox/sandbox/THIRD_PARTY_NOTICES.md /usr/share/doc/workplace/notices/sandbox.md
COPY --chmod=0644 crates/apps/cli/THIRD_PARTY_NOTICES.md /usr/share/doc/workplace/notices/cli.md
COPY --chmod=0644 apps/web/THIRD_PARTY_NOTICES.md /usr/share/doc/workplace/notices/web.md
COPY --chmod=0644 sdks/analytics-web/THIRD_PARTY_NOTICES.md /usr/share/doc/workplace/notices/analytics-web.md
COPY --chmod=0644 sdks/flags-web/THIRD_PARTY_NOTICES.md /usr/share/doc/workplace/notices/flags-web.md
COPY --chmod=0755 dev/licences/image-inventory.sh /usr/local/share/workplace/image-inventory.sh
COPY --chmod=0644 images/harness/SOURCE-NOTICE.txt /usr/local/share/workplace/SOURCE-NOTICE.txt
ARG RELEASE_URL="the release page of the project repository"
RUN sh /usr/local/share/workplace/image-inventory.sh > /usr/share/doc/workplace/image-inventory.tsv \
 && RELEASE_URL="$RELEASE_URL" awk '{ i = index($0, "@RELEASE_URL@"); if (i) $0 = substr($0, 1, i - 1) ENVIRON["RELEASE_URL"] substr($0, i + 13); print }' \
    /usr/local/share/workplace/SOURCE-NOTICE.txt > /usr/share/doc/workplace/SOURCE-NOTICE.txt \
 && chmod 0644 /usr/share/doc/workplace/image-inventory.tsv /usr/share/doc/workplace/SOURCE-NOTICE.txt \
 && chmod -R a+rX /usr/share/doc/workplace \
 && test -s /usr/share/doc/workplace/image-inventory.tsv
USER 10001:10001
EXPOSE 8080 8081
CMD ["harness-server", "serve"]
