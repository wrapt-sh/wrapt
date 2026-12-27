#!/usr/bin/env bash
# 10-docker: Docker CE, containerd, compose and buildx at pinned versions from download.docker.com.
set -euo pipefail
# shellcheck source=../lib/common.sh
source "$(dirname "$0")/../lib/common.sh"
export DEBIAN_FRONTEND=noninteractive

engine="$(version docker.engine)"
containerd="$(version docker.containerd)"
compose="$(version docker.compose)"
buildx="$(version docker.buildx)"
release="$(version docker.release)"
containerd_release="$(version docker.containerd_release)"

install -d -m 0755 /etc/apt/keyrings
fetch https://download.docker.com/linux/ubuntu/gpg "$(version docker.gpg_sha256)" /etc/apt/keyrings/docker.asc
chmod 0644 /etc/apt/keyrings/docker.asc
cat >/etc/apt/sources.list.d/docker.sources <<SRC
Types: deb
URIs: https://download.docker.com/linux/ubuntu
Suites: noble
Components: stable
Architectures: $(dpkg --print-architecture)
Signed-By: /etc/apt/keyrings/docker.asc
SRC

apt_update
pkgs=(
  "docker-ce=5:${engine}-${release}"
  "docker-ce-cli=5:${engine}-${release}"
  "containerd.io=${containerd}-${containerd_release}"
  "docker-compose-plugin=${compose}-${release}"
  "docker-buildx-plugin=${buildx}-${release}"
)
apt_install "${pkgs[@]}"
# Only the pinned versions: a later `apt-get upgrade` must not move them.
apt-mark hold docker-ce docker-ce-cli containerd.io docker-compose-plugin docker-buildx-plugin

# dev drives dockerd without sudo.
usermod -aG docker dev

apt_clean
dpkg-query -W docker-ce docker-ce-cli containerd.io docker-compose-plugin docker-buildx-plugin
