#!/usr/bin/env bash
# 40-agents: Codex as a pinned native binary in /usr/local/bin (root-owned, so the dev user cannot
# replace it and no updater can write), and /opt/wrapt/agent-driver with the Codex SDK and the driver
# sources installed from a committed lockfile. The other agents are layers, installed by
# 50-harness-tools.sh: Claude Code and its SDK (layers/anthropic) and OpenCode (layers/upstream). No
# agent updates itself: DISABLE_AUTOUPDATER=1 reaches every process (Dockerfile ENV, /etc/environment,
# login shells).
set -euo pipefail
# shellcheck source=../lib/common.sh
source "$(dirname "$0")/../lib/common.sh"

a="$(arch)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# Codex: GitHub release rust-v<version>, a tarball holding one musl binary.
cx="$(version tools.codex.version)"
case "$a" in arm64) triple=aarch64-unknown-linux-musl ;; amd64) triple=x86_64-unknown-linux-musl ;; esac
fetch "https://github.com/openai/codex/releases/download/rust-v${cx}/codex-${triple}.tar.gz" "$(tool_sha256 codex)" "$work/codex.tgz"
install -d "$work/codex"
tar -xzf "$work/codex.tgz" -C "$work/codex"
install -m 0755 -o root -g root "$work/codex/codex-${triple}" /usr/local/bin/codex

# No updaters, for every kind of process (OpenCode has its own switch).
env_base_set DISABLE_AUTOUPDATER 1
env_base_set OPENCODE_DISABLE_AUTOUPDATE 1
cat >/etc/profile.d/wrapt-agents.sh <<'PROFILE'
# Agents of the thread image (provision.d/40-agents.sh): never update themselves.
export DISABLE_AUTOUPDATER=1
export OPENCODE_DISABLE_AUTOUPDATE=1
PROFILE
chmod 0644 /etc/profile.d/wrapt-agents.sh

# Codex SDK: the system codex binary is used, so the SDK's optional platform packages
# (bundled binaries) are not installed. Lifecycle scripts stay off. Node 24 comes from mise.
drv=/opt/wrapt/agent-driver
install -d -m 0755 -o root -g root /opt/wrapt "$drv"
install -m 0644 -o root -g root "$WRAPT_LIB_DIR/agent-driver/package.json" "$WRAPT_LIB_DIR/agent-driver/package-lock.json" "$drv/"
install -d -m 0755 -o root -g root "$drv/src"
cp -R "$WRAPT_LIB_DIR/agent-driver/src/." "$drv/src/"
export npm_config_cache="$work/npm" npm_config_update_notifier=false npm_config_audit=false npm_config_fund=false
(cd "$drv" && npm ci --omit=dev --omit=optional --ignore-scripts)
chown -R root:root "$drv"
chmod -R go-w "$drv"

# Type stripping must resolve the .ts module graph, not just check JavaScript syntax.
node --input-type=module -e 'await import("/opt/wrapt/agent-driver/src/protocol.ts")'

# Self-checks, from the build's environment.
[ "$(codex --version | grep -oE '[0-9]+\.[0-9]+\.[0-9]+' | head -1)" = "$cx" ] || die "codex --version is $(codex --version)"
sdk_codex="$(jq -r .version "$drv/node_modules/@openai/codex-sdk/package.json")"
[ "$sdk_codex" = "$(version agents.codex_sdk)" ] || die "codex-sdk is $sdk_codex"
(cd "$drv" && node --input-type=module -e 'await import("@openai/codex-sdk")')

# shellcheck disable=SC2016  # jq variables, not shell
image_fragment 40-agents '{tools: {codex: $cx, codex_sdk: $sx}}' \
  --arg cx "$cx" --arg sx "$sdk_codex"

rm -rf /root/.cache /root/.npm /root/.claude /root/.codex
log finished
