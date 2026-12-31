#!/usr/bin/env bash
# Hook of the upstream layer, run as root by provision.d/50-harness-tools.sh after OpenCode and cargo-binstall
# (harness.json) are in /usr/local/bin. Installs Bun through mise, next to the other toolchains of 20-mise.sh.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
export VERSIONS_TOML="$here/versions.toml"
# shellcheck source=../../lib/common.sh
source "$(dirname "$here")/../lib/common.sh"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
pin() { jq -r --arg id "$1" '[.harness.tools[] | select(.id == $id)][0].version' "$here/harness.json"; }

bun="$(version mise.bun)"
sed -i -e '/^bun = /d' /etc/mise/config.toml
printf 'bun = "%s"\n' "$bun" >>/etc/mise/config.toml
export MISE_CACHE_DIR="$work/cache" MISE_STATE_DIR="$work/state" MISE_CONFIG_DIR="$work/config"
MISE_YES=1 mise install --yes "bun@$bun"
mise reshim
rm -rf "$MISE_DATA_DIR/downloads"
# Only what is new: a chown of the whole directory would copy every toolchain into this layer.
find "$MISE_DATA_DIR" ! -user dev -exec chown -h dev:dev {} +

# Self-checks, from the build's environment. OpenCode gets a scratch home, so nothing is written into root's.
oc="$(HOME="$work" XDG_DATA_HOME="$work/d" XDG_CONFIG_HOME="$work/c" XDG_STATE_HOME="$work/s" XDG_CACHE_HOME="$work/k" \
  OPENCODE_DISABLE_AUTOUPDATE=1 opencode --version | grep -oE '[0-9]+\.[0-9]+\.[0-9]+' | head -1)"
[ "$oc" = "$(pin opencode)" ] || die "opencode --version is $oc"
binstall="$(cargo binstall -V)"
[ "$binstall" = "$(pin cargo-binstall)" ] || die "cargo binstall -V is $binstall"
[ "$(bun --version)" = "$bun" ] || die "bun --version is $(bun --version)"

# shellcheck disable=SC2016  # jq variables, not shell
image_fragment 50-upstream '{tools: {opencode: $oc, cargo_binstall: $binstall, bun: $bun}}' \
  --arg oc "$oc" --arg binstall "$binstall" --arg bun "$bun"

rm -rf /root/.cache /root/.local/state/mise
log finished
