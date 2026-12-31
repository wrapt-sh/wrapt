#!/usr/bin/env bash
# 99-metadata: /etc/wrapt/image.json from the live tools (plan section 5.4).
# Later groups drop JSON fragments into /etc/wrapt/image.d/*.json; they are merged on top.
set -euo pipefail
# shellcheck source=../lib/common.sh
source "$(dirname "$0")/../lib/common.sh"

first_version() { grep -oE '[0-9]+\.[0-9]+(\.[0-9]+)*' | head -1; }
pkg() { dpkg-query -W -f='${Version}' "$1"; }

install -d -m 0755 /etc/wrapt/image.d
tmp="$(mktemp)"
threadd_version="$(wrapt-threadd --version)"
[[ "$threadd_version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "wrapt-threadd did not report a crate version"
jq -n \
  --arg image "$(version image.name)" \
  --arg version "${IMAGE_VERSION:-harness-dev}" \
  --arg channel "${CHANNEL:-canary}" \
  --arg arch "$(arch)" \
  --arg built_at "$(date -u +%Y-%m-%dT%H:%M:%SZ)" \
  --arg commit "${COMMIT:-unknown}" \
  --arg base "$(version image.base)" \
  --arg snapshot "$(version image.apt_snapshot)" \
  --arg ubuntu "$(
    # shellcheck source=/dev/null  # supplied by Ubuntu inside the image
    . /etc/os-release && echo "$VERSION_ID"
  )" \
  --arg docker "$(pkg docker-ce | sed -E 's/^[0-9]+://; s/-.*//')" \
  --arg containerd "$(pkg containerd.io | sed -E 's/-.*//')" \
  --arg compose "$(pkg docker-compose-plugin | sed -E 's/-.*//')" \
  --arg buildx "$(pkg docker-buildx-plugin | sed -E 's/-.*//')" \
  --arg gh "$(gh --version | first_version)" \
  --arg yq "$(yq --version | first_version)" \
  --arg just "$(just --version | first_version)" \
  --arg tmux "$(tmux -V | first_version)" \
  --arg git "$(git --version | first_version)" \
  --arg jq "$(jq --version | first_version)" \
  --arg openssh "$(pkg openssh-server | sed -E 's/-.*//')" \
  --arg threadd "$threadd_version" \
  '{image: $image, threadd: $threadd, version: $version, channel: $channel, arch: $arch, built_at: $built_at,
    commit: $commit, base: $base, apt_snapshot: $snapshot,
    tools: {ubuntu: $ubuntu, docker: $docker, containerd: $containerd, compose: $compose, buildx: $buildx,
            gh: $gh, yq: $yq, just: $just, tmux: $tmux, git: $git, jq: $jq, openssh: $openssh}}' >"$tmp"

shopt -s nullglob
fragments=(/etc/wrapt/image.d/*.json)
if [ "${#fragments[@]}" -gt 0 ]; then
  jq -s 'reduce .[] as $f ({}; . * $f)' "$tmp" "${fragments[@]}" >/etc/wrapt/image.json
else
  install -m 0644 "$tmp" /etc/wrapt/image.json
fi
chmod 0644 /etc/wrapt/image.json
rm -f "$tmp"
# gh keeps an id of the computer it ran on: every copy of the image would have the same one.
rm -rf /root/.local/state/gh
jq . /etc/wrapt/image.json
