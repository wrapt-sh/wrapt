# wrapt-thread (ADR-0051, AG1). Build from the repository root:
#   docker build -f images/thread/Dockerfile --target image .     (images/thread/build.sh does this)
#
# One RUN per provisioning step, each COPYing only its own script (plan D1), so editing a late
# step does not rebuild the earlier ones. The RUN lines name /usr/local/lib/wrapt/... so that
# images/thread/clean.sh can find this package's build-cache records by description.
# Stage `scan` (G5) scans the image for secrets (plan D17); the default build target is `image`.

# Keep in sync with image.base in versions.toml (images/thread/check-versions.sh compares them).
ARG BASE_IMAGE=ubuntu:24.04@sha256:68ee22004a9109b44973313b02ff7b1de250f1de0f5ecb628d73f579aaff33ac

# The stage (or image tag) the `scan` stage below scans; a global ARG, since FROM uses it.
ARG SCAN_BASE=image

# The Wrapt CLI and threadd, built from this repository. Only the Cargo workspace is copied, so
# editing the image files does not rebuild them. CI publishes with a registry cache (mode=max), which
# does not carry BuildKit cache mounts, so the dependencies are a cargo-chef layer, as in
# images/harness/Dockerfile. images-thread.yml reads the packages of the `RUN cargo build` line to
# find the crates it watches; images/thread/clean.sh finds these cache records by "-p wrapt-threadd".
FROM rust:1.99-slim-bookworm AS wrapt-cli-chef
ENV SQLX_OFFLINE=true CARGO_TERM_COLOR=never
WORKDIR /src
RUN apt-get update \
    && apt-get install -y --no-install-recommends pkg-config libssl-dev build-essential \
        libclang-dev \
    && rm -rf /var/lib/apt/lists/* \
    && cargo install --locked cargo-chef --version 0.1.78

FROM wrapt-cli-chef AS wrapt-cli-planner
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY .cargo/ .cargo/
COPY .config/ .config/
COPY crates/ crates/
COPY fixtures/people.json fixtures/people.json
COPY compose.selfhost.yaml .env.selfhost.example ./
COPY xtask/ xtask/
COPY sdks/plugin-sdk/ sdks/plugin-sdk/
COPY sdks/runner-api/ sdks/runner-api/
COPY sdks/runner-sdk/ sdks/runner-sdk/
COPY workspace-hack/ workspace-hack/
RUN cargo chef prepare --recipe-path recipe.json

FROM wrapt-cli-chef AS wrapt-cli
COPY --from=wrapt-cli-planner /src/recipe.json recipe.json
RUN cargo chef cook --release --locked --recipe-path recipe.json -p wrapt-cli -p wrapt-threadd
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY .cargo/ .cargo/
COPY .config/ .config/
COPY crates/ crates/
COPY fixtures/people.json fixtures/people.json
COPY compose.selfhost.yaml .env.selfhost.example ./
COPY xtask/ xtask/
COPY sdks/plugin-sdk/ sdks/plugin-sdk/
COPY sdks/runner-api/ sdks/runner-api/
COPY sdks/runner-sdk/ sdks/runner-sdk/
COPY workspace-hack/ workspace-hack/
RUN cargo build --locked --release -p wrapt-cli -p wrapt-threadd \
    && mkdir -p /out \
    && cp target/release/wrapt /out/wrapt \
    && cp target/release/wrapt-threadd /out/wrapt-threadd

FROM ${BASE_IMAGE} AS image
ARG DEBIAN_FRONTEND=noninteractive
ENV container=docker

COPY images/thread/versions.toml /usr/local/lib/wrapt/versions.toml
COPY images/thread/lib/ /usr/local/lib/wrapt/lib/

COPY images/thread/provision.d/00-base.sh /usr/local/lib/wrapt/provision.d/00-base.sh
RUN /usr/local/lib/wrapt/provision.d/00-base.sh

COPY images/thread/provision.d/05-cli-tools.sh /usr/local/lib/wrapt/provision.d/05-cli-tools.sh
RUN /usr/local/lib/wrapt/provision.d/05-cli-tools.sh

COPY images/thread/provision.d/10-docker.sh /usr/local/lib/wrapt/provision.d/10-docker.sh
RUN /usr/local/lib/wrapt/provision.d/10-docker.sh

# Toolchains (G2): system-wide under /opt, owned by dev. These ENV values are the same ones the
# steps write to /etc/wrapt/environment.base, /etc/environment and /etc/profile.d (u-20 compares).
ENV MISE_DATA_DIR=/opt/mise \
    CARGO_HOME=/opt/cargo \
    RUSTUP_HOME=/opt/rustup \
    COREPACK_HOME=/opt/corepack \
    COREPACK_ENABLE_DOWNLOAD_PROMPT=0 \
    COREPACK_ENABLE_AUTO_PIN=0 \
    PLAYWRIGHT_BROWSERS_PATH=/opt/wrapt/ms-playwright \
    PATH=/opt/mise/shims:/opt/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

COPY images/thread/provision.d/20-mise.sh /usr/local/lib/wrapt/provision.d/20-mise.sh
RUN /usr/local/lib/wrapt/provision.d/20-mise.sh

COPY images/thread/provision.d/25-rust.sh /usr/local/lib/wrapt/provision.d/25-rust.sh
RUN /usr/local/lib/wrapt/provision.d/25-rust.sh

COPY images/thread/provision.d/30-php.sh /usr/local/lib/wrapt/provision.d/30-php.sh
RUN /usr/local/lib/wrapt/provision.d/30-php.sh

COPY images/thread/provision.d/35-playwright.sh /usr/local/lib/wrapt/provision.d/35-playwright.sh
RUN /usr/local/lib/wrapt/provision.d/35-playwright.sh

# Agents, harness tools and the Wrapt CLI (G3). No step here updates itself: the variable reaches every
# process (the steps also write it to /etc/environment and /etc/profile.d; u-30 checks).
ENV DISABLE_AUTOUPDATER=1 OPENCODE_DISABLE_AUTOUPDATE=1

COPY images/thread/agent-driver/ /usr/local/lib/wrapt/agent-driver/
COPY images/thread/provision.d/40-agents.sh /usr/local/lib/wrapt/provision.d/40-agents.sh
RUN /usr/local/lib/wrapt/provision.d/40-agents.sh

# Harness tools (OS7d-3a): the tools of the manifests named by WRAPT_HARNESS_MANIFESTS (space-separated
# paths under images/thread/layers/, for example `<layer>/harness.json`). The default is none: the base image holds
# no company tool, no proprietary agent component and nothing of layers/upstream (OpenCode, Bun, cargo-binstall).
# A layer with a post-install.sh hook runs it here, before 60-wrapt.sh adds its skills. layers/anthropic/harness.json is the Claude Code binary and, through its hook, the
# Claude Agent SDK in /opt/wrapt/agent-sdk (OS7d-3b); without it, Claude threads fail with agent_unavailable.
ARG WRAPT_HARNESS_MANIFESTS=""
COPY images/thread/layers/ /usr/local/lib/wrapt/layers/
COPY images/thread/provision.d/50-harness-tools.sh /usr/local/lib/wrapt/provision.d/50-harness-tools.sh
RUN WRAPT_HARNESS_MANIFESTS="${WRAPT_HARNESS_MANIFESTS}" \
    /usr/local/lib/wrapt/provision.d/50-harness-tools.sh

# Both Rust binaries arrive through a bind mount of the wrapt-cli stage: no layer of their own. The Wrapt
# plugin, the local marketplace and the company skills are staged next to the scripts (WRAPT_LIB_DIR).
COPY sdks/agent-plugin/ /usr/local/lib/wrapt/sdks/agent-plugin/
COPY images/thread/plugins/ /usr/local/lib/wrapt/plugins/
COPY images/thread/skills/ /usr/local/lib/wrapt/skills/
COPY images/thread/files/usr/local/bin/wrapt /usr/local/lib/wrapt/files/usr/local/bin/wrapt
COPY images/thread/provision.d/60-wrapt.sh /usr/local/lib/wrapt/provision.d/60-wrapt.sh
RUN --mount=type=bind,from=wrapt-cli,source=/out,target=/mnt/wrapt-cli \
    /usr/local/lib/wrapt/provision.d/60-wrapt.sh

# Mirrors and warmed caches (G5, plan D11): only with the BuildKit secret github_token
# (docker build --secret id=github_token,src=<file>); without it the step records the skip. The repositories
# come from the build argument WRAPT_MIRROR_REPOS (space-separated `owner/name`, default empty: the step
# records "no repositories configured").
ARG WRAPT_MIRROR_REPOS=""
COPY images/thread/provision.d/80-mirrors.sh /usr/local/lib/wrapt/provision.d/80-mirrors.sh
RUN --mount=type=secret,id=github_token,required=false \
    WRAPT_MIRROR_REPOS="${WRAPT_MIRROR_REPOS}" \
    /usr/local/lib/wrapt/provision.d/80-mirrors.sh

# Static configuration last (plan D1): systemd units, tmpfiles, sshd, start-contract scripts.
COPY images/thread/files/ /
COPY images/thread/provision.d/90-config.sh /usr/local/lib/wrapt/provision.d/90-config.sh
RUN /usr/local/lib/wrapt/provision.d/90-config.sh

# Notices, inventory and components list (OS1c-3, ADR-0114): staged, then installed under /usr/share/doc/wrapt.
COPY LICENSE NOTICE THIRD_PARTY_NOTICES.md /usr/local/lib/wrapt/notices-src/
COPY crates/apps/cli/THIRD_PARTY_NOTICES.md /usr/local/lib/wrapt/notices-src/cli.md
COPY crates/sandbox/threadd/THIRD_PARTY_NOTICES.md /usr/local/lib/wrapt/notices-src/threadd.md
COPY dev/licences/image-inventory.sh /usr/local/lib/wrapt/notices-src/image-inventory.sh
COPY images/thread/components.json /usr/local/lib/wrapt/notices-src/components.json
COPY images/thread/third-party/ /usr/local/lib/wrapt/notices-src/third-party/
COPY images/thread/provision.d/96-notices.sh /usr/local/lib/wrapt/provision.d/96-notices.sh
RUN /usr/local/lib/wrapt/provision.d/96-notices.sh

# Not run here: somebody who downloaded the image adds the layers with it, on their own computer.
COPY images/thread/add-layers.sh /usr/local/lib/wrapt/add-layers.sh

ARG IMAGE_VERSION=harness-dev
ARG CHANNEL=canary
ARG COMMIT=unknown
COPY images/thread/provision.d/99-metadata.sh /usr/local/lib/wrapt/provision.d/99-metadata.sh
RUN IMAGE_VERSION="${IMAGE_VERSION}" CHANNEL="${CHANNEL}" COMMIT="${COMMIT}" /usr/local/lib/wrapt/provision.d/99-metadata.sh

LABEL org.opencontainers.image.title="wrapt-thread" \
      org.opencontainers.image.licenses="Apache-2.0" \
      org.opencontainers.image.description="Wrapt thread sandbox image (ADR-0051)" \
      org.opencontainers.image.version="${IMAGE_VERSION}" \
      org.opencontainers.image.revision="${COMMIT}"

# systemd is PID 1 (plan D2). Run contract (section 5.2), only on an isolated host:
#   docker run -d --privileged --cgroupns=private --tmpfs /run --tmpfs /run/lock -v <volume>:/data wrapt-thread:<tag>
STOPSIGNAL SIGRTMIN+3
ENTRYPOINT ["/usr/local/sbin/wrapt-container-init"]

# Secret scan (plan D17): `docker build --target scan` fails on any gitleaks finding in the image's files.
# SCAN_BASE is the stage to scan, or an existing image tag (tests/cases/u-51-scan.sh scans the tested image and a
# throwaway copy with a planted token). The scanner and its configuration live in /opt/scan, which the
# configuration excludes.
FROM ${SCAN_BASE} AS scan
ENV WRAPT_LIB_DIR=/opt/scan
ARG SCAN_ROOTS=/
COPY images/thread/versions.toml /opt/scan/versions.toml
COPY images/thread/lib/ /opt/scan/lib/
COPY images/thread/gitleaks.toml /opt/scan/gitleaks.toml
COPY images/thread/scan.sh /opt/scan/scan.sh
RUN SCAN_ROOTS="${SCAN_ROOTS}" /opt/scan/scan.sh
