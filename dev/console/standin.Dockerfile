# syntax=docker/dockerfile:1
# Non-privileged Docker Desktop topology stand-in, not AG1's systemd thread image.
FROM rust:1.99-slim-bookworm AS builder
ENV CARGO_BUILD_JOBS=4 CARGO_INCREMENTAL=0 CARGO_HTTP_USER_AGENT=wrapt-build-agent SQLX_OFFLINE=true
WORKDIR /src
RUN apt-get update \
    && apt-get install -y --no-install-recommends pkg-config libssl-dev build-essential \
    && rm -rf /var/lib/apt/lists/*
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/target \
    cargo build --locked --release -p wrapt-threadd \
    && mkdir -p /out && cp target/release/wrapt-threadd /out/

FROM ubuntu:24.04 AS runtime
RUN printf '#!/bin/sh\nexit 101\n' > /usr/sbin/policy-rc.d \
    && chmod 755 /usr/sbin/policy-rc.d \
    && apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
       tmux openssh-server python3 util-linux ca-certificates netcat-openbsd \
    && rm -rf /var/lib/apt/lists/* /usr/sbin/policy-rc.d /etc/ssh/ssh_host_* \
    && if id ubuntu >/dev/null 2>&1; then userdel -r ubuntu; fi \
    && useradd --uid 1000 --create-home --shell /bin/bash dev \
    && passwd -d dev \
    && mkdir -p /data/workspace /srv/preview \
    && chown dev:dev /data/workspace \
    && printf 'wrapt console preview\n' > /srv/preview/marker.txt
COPY --from=builder /out/wrapt-threadd /usr/local/bin/wrapt-threadd
RUN <<'BUILD'
cat > /etc/ssh/sshd_config <<'SSHD'
ListenAddress 127.0.0.1
Port 22
HostKey /etc/ssh/ssh_host_ed25519_key
TrustedUserCAKeys /run/wrapt/ssh/user_ca.pub
AuthorizedKeysFile none
PasswordAuthentication no
KbdInteractiveAuthentication no
UsePAM no
PermitRootLogin no
AllowUsers dev
PidFile /run/sshd.pid
SSHD
cat > /usr/local/bin/console-standin <<'SCRIPT'
#!/bin/bash
set -euo pipefail
install -d -o dev -g dev /run/wrapt /run/wrapt/threadd
install -d /run/wrapt/tunnel /run/wrapt/ssh /run/sshd
# Test delivers all credentials via stdin onto tmpfs before opening this gate.
while [ ! -f /run/wrapt/console-ready ]; do sleep 0.1; done
ssh-keygen -A
/usr/sbin/sshd -e
setpriv --reuid=dev --regid=dev --init-groups \
    python3 -m http.server 18080 --bind 127.0.0.1 --directory /srv/preview &
until python3 -c "import socket; socket.create_connection(('127.0.0.1',18080),1).close()" >/dev/null 2>&1; do sleep 0.1; done
exec wrapt-threadd serve
SCRIPT
chmod 755 /usr/local/bin/console-standin
BUILD
STOPSIGNAL SIGTERM
ENTRYPOINT ["/usr/local/bin/console-standin"]
