#!/usr/bin/env bash
# 05-cli-tools: gh, git-lfs, yq and just from release artefacts, verified by sha256 for the build arch.
# The real gh goes to /usr/local/libexec/wrapt/gh; /usr/local/bin/gh is the thread wrapper (files/usr/local/bin/gh)
# that adds a token from wrapt-threadd git-credential.
set -euo pipefail
# shellcheck source=../lib/common.sh
source "$(dirname "$0")/../lib/common.sh"

a="$(arch)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# gh: gh_<v>_linux_<arch>.tar.gz
v="$(version tools.gh.version)"
fetch "https://github.com/cli/cli/releases/download/v${v}/gh_${v}_linux_${a}.tar.gz" "$(tool_sha256 gh)" "$tmp/gh.tgz"
tar -xzf "$tmp/gh.tgz" -C "$tmp"
install -d -m 0755 /usr/local/libexec/wrapt
install -m 0755 "$tmp/gh_${v}_linux_${a}/bin/gh" /usr/local/libexec/wrapt/gh

# git-lfs: upstream release (the Ubuntu package is built with an old Go toolchain)
v="$(version tools.git-lfs.version)"
fetch "https://github.com/git-lfs/git-lfs/releases/download/v${v}/git-lfs-linux-${a}-v${v}.tar.gz" "$(tool_sha256 git-lfs)" "$tmp/git-lfs.tgz"
tar -xzf "$tmp/git-lfs.tgz" -C "$tmp"
install -m 0755 "$tmp/git-lfs-${v}/git-lfs" /usr/local/bin/git-lfs

# yq: a single binary
v="$(version tools.yq.version)"
fetch "https://github.com/mikefarah/yq/releases/download/v${v}/yq_linux_${a}" "$(tool_sha256 yq)" "$tmp/yq"
install -m 0755 "$tmp/yq" /usr/local/bin/yq

# just: musl builds
v="$(version tools.just.version)"
case "$a" in arm64) triple=aarch64-unknown-linux-musl ;; amd64) triple=x86_64-unknown-linux-musl ;; esac
fetch "https://github.com/casey/just/releases/download/${v}/just-${v}-${triple}.tar.gz" "$(tool_sha256 just)" "$tmp/just.tgz"
tar -xzf "$tmp/just.tgz" -C "$tmp" just
install -m 0755 "$tmp/just" /usr/local/bin/just

/usr/local/libexec/wrapt/gh --version | head -1
git-lfs version
yq --version
just --version
