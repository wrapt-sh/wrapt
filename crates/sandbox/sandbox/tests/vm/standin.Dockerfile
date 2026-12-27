# linux/arm64 digest from Docker Hub's library/ubuntu:24.04 tag API, 2026-10-25:
# https://hub.docker.com/v2/repositories/library/ubuntu/tags/24.04
# Verified against registry-1.docker.io/v2/library/ubuntu/manifests/<digest>.
FROM ubuntu:24.04@sha256:18b33ff3829707f31ada654a963b9ee35f2e6f0241b964bd17a22a9b330cb63d

ENV container=docker

RUN printf '#!/bin/sh\nexit 101\n' > /usr/sbin/policy-rc.d \
    && chmod 755 /usr/sbin/policy-rc.d \
    && apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
       systemd systemd-sysv iproute2 iputils-ping curl netcat-openbsd jq \
       util-linux ca-certificates dnsutils procps \
    && rm -rf /var/lib/apt/lists/* /usr/sbin/policy-rc.d \
    && if id ubuntu >/dev/null 2>&1; then userdel -r ubuntu; fi \
    && useradd --uid 1000 --create-home --shell /bin/bash dev \
    && mkdir -p /etc/wrapt /data \
    && systemctl mask getty@.service console-getty.service container-getty@.service \
       getty-static.service systemd-logind.service systemd-resolved.service \
       systemd-networkd.service systemd-networkd.socket systemd-networkd-wait-online.service \
       systemd-remount-fs.service systemd-modules-load.service systemd-sysctl.service \
       systemd-udevd.service systemd-udevd-control.socket systemd-udevd-kernel.socket \
       systemd-udev-trigger.service systemd-random-seed.service systemd-firstboot.service \
       systemd-update-utmp.service systemd-update-utmp-runlevel.service \
       systemd-hwdb-update.service systemd-binfmt.service systemd-pstore.service \
       systemd-timesyncd.service sys-kernel-debug.mount sys-kernel-tracing.mount \
       sys-kernel-config.mount dev-hugepages.mount \
    && systemctl set-default multi-user.target

COPY docker.service wrapt-data-init.service /etc/systemd/system/
COPY wrapt.conf /usr/lib/tmpfiles.d/wrapt.conf
COPY --chmod=755 wrapt-apply-environment /usr/local/sbin/wrapt-apply-environment
RUN systemctl enable docker.service wrapt-data-init.service

STOPSIGNAL SIGRTMIN+3
ENTRYPOINT ["/sbin/init"]
