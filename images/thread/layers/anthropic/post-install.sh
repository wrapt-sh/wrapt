#!/usr/bin/env bash
# Anthropic fragment hook (OS7d-3b), run by provision.d/50-harness-tools.sh after the layer's tool (`claude`, from
# harness.json) is installed in /usr/local/bin (root-owned). It installs the Claude Agent SDK, which agent-driver loads
# from the fixed directory /opt/wrapt/agent-sdk (src/claude-sdk.ts): from sdk/package.json and its lockfile, root-owned
# and read-only for the dev user. The system `claude` binary is used, so the SDK's optional platform packages (bundled
# binaries) stay out (--omit=optional); lifecycle scripts stay off. Node 24 comes from mise. DISABLE_AUTOUPDATER=1 is set
# by the base image (Dockerfile ENV and 40-agents.sh).
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
export VERSIONS_TOML="$here/versions.toml"
# shellcheck source=../../lib/common.sh
source "$(dirname "$here")/../lib/common.sh"

manifest="$here/harness.json"
cc="$(jq -r '[.harness.tools[] | select(.id == "claude")][0].version' "$manifest")"
if [ -z "$cc" ] || [ "$cc" = null ]; then die "harness.json has no claude tool"; fi
sdk_want="$(version agents.claude_agent_sdk)"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

sdk=/opt/wrapt/agent-sdk
install -d -m 0755 -o root -g root /opt/wrapt "$sdk"
install -m 0644 -o root -g root "$here/sdk/package.json" "$here/sdk/package-lock.json" "$sdk/"
export npm_config_cache="$work/npm" npm_config_update_notifier=false npm_config_audit=false npm_config_fund=false
(cd "$sdk" && npm ci --omit=dev --omit=optional --ignore-scripts)
chown -R root:root "$sdk"
chmod -R go-w "$sdk"

# Self-checks, from the build's environment.
[ "$(claude --version | grep -oE '^[0-9]+\.[0-9]+\.[0-9]+')" = "$cc" ] || die "claude --version is $(claude --version)"
sdk_have="$(jq -r .version "$sdk/node_modules/@anthropic-ai/claude-agent-sdk/package.json")"
[ "$sdk_have" = "$sdk_want" ] || die "claude-agent-sdk is $sdk_have"
[ "${sdk_have##*.}" = "${cc##*.}" ] || die "SDK $sdk_have does not pair with Claude Code $cc"
(cd "$sdk" && node --input-type=module -e 'await import("@anthropic-ai/claude-agent-sdk")')

# shellcheck disable=SC2016  # jq variables, not shell
image_fragment 50-anthropic '{tools: {claude_code: $cc, claude_agent_sdk: $sc}}' \
  --arg cc "$cc" --arg sc "$sdk_have"

rm -rf /root/.cache /root/.npm /root/.claude
log finished
