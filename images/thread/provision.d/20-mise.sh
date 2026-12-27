#!/usr/bin/env bash
# 20-mise: mise (pinned, sha256) and the language runtimes it manages, system-wide under /opt/mise:
# Node 24 (default) and 22 (with npm 11 in place of its bundled npm 10), pnpm and yarn through corepack (prepared offline), Bun, Go, Python 3.13
# (default) and 3.12, and uv. The dev user owns /opt/mise and /opt/corepack, so it can install more.
set -euo pipefail
# shellcheck source=../lib/common.sh
source "$(dirname "$0")/../lib/common.sh"

case "$(arch)" in arm64) m=arm64 ;; amd64) m=x64 ;; esac
v="$(version tools.mise.version)"
fetch "https://github.com/jdx/mise/releases/download/v${v}/mise-v${v}-linux-${m}" "$(tool_sha256 mise)" /usr/local/bin/mise
chmod 0755 /usr/local/bin/mise

node_default="$(version mise.node_default)"
node_alt="$(version mise.node_alt)"
python_default="$(version mise.python_default)"
python_alt="$(version mise.python_alt)"

# System configuration: exact versions, so resolving them never needs the network. The first
# version of a tool is the default (it comes first on PATH through the shims).
install -d -m 0755 /etc/mise
cat >/etc/mise/config.toml <<CONF
# Written by provision.d/20-mise.sh. Repos pin other versions with .mise.toml or .tool-versions.
[tools]
node = ["${node_default}", "${node_alt}"]
python = ["${python_default}", "${python_alt}"]
go = "$(version mise.go)"
bun = "$(version mise.bun)"
uv = "$(version mise.uv)"
CONF

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
export MISE_CACHE_DIR="$work/cache" MISE_STATE_DIR="$work/state" MISE_CONFIG_DIR="$work/config"
install -d -m 0755 "$MISE_DATA_DIR"
MISE_YES=1 mise install --yes
mise reshim

# npm 11 into Node 22: every Node 22 release bundles npm 10 with cross-spawn 7.0.6
# (GHSA-ghv9-86vm-4v8m, critical, fixed in 7.1.0), which the Grype gate rejects. The npm registry tarball (npm 11
# bundles all its dependencies, so no network is needed now or later) replaces Node 22's npm tree, verified by the
# sha256 in versions.toml and the sha512 integrity the registry publishes. Node 24 keeps the npm 11 it ships.
npm_v="$(version tools.npm.version)"
npm_tgz="$work/npm-${npm_v}.tgz"
fetch "https://registry.npmjs.org/npm/-/npm-${npm_v}.tgz" "$(tool_sha256 npm)" "$npm_tgz"
[ "sha512-$(openssl dgst -sha512 -binary "$npm_tgz" | base64 -w0)" = "$(version tools.npm.integrity)" ] || die "sha512 integrity mismatch for npm-${npm_v}.tgz"
node22_dir="$(mise where "node@${node_alt}")"
[ -d "$node22_dir/lib/node_modules/npm" ] || die "no npm under $node22_dir"
rm -rf "$node22_dir/lib/node_modules/npm"
install -d -m 0755 "$node22_dir/lib/node_modules/npm"
tar -xzf "$npm_tgz" -C "$node22_dir/lib/node_modules/npm" --strip-components=1
[ "$(mise exec "node@${node_alt}" -- npm --version)" = "$npm_v" ] || die "npm under Node ${node_alt} is not ${npm_v}"
[ -z "$(find "$node22_dir" -type d -name cross-spawn)" ] || die "cross-spawn remains under $node22_dir"

# corepack: shims in /usr/local/bin run the default Node's corepack; the package managers are
# prepared into COREPACK_HOME, so `pnpm` and `yarn` work without a network.
export COREPACK_ENABLE_DOWNLOAD_PROMPT=0 COREPACK_ENABLE_AUTO_PIN=0
install -d -m 0755 "$COREPACK_HOME"
corepack enable --install-directory /usr/local/bin pnpm yarn
corepack prepare "pnpm@$(version corepack.pnpm)" --activate
corepack prepare "yarn@$(version corepack.yarn)" --activate

# Self-check, from the build's environment.
[ "$(node --version)" = "v${node_default}" ] || die "default node is $(node --version)"
[ "$(python3 --version)" = "Python ${python_default}" ] || die "default python is $(python3 --version)"
go version
bun --version
uv --version
(cd "$work" && pnpm --version && yarn --version)
[ "$(cd "$work" && mise exec "node@${node_alt}" -- pnpm --version)" = "$(version corepack.pnpm)" ] || die "pnpm does not run under Node ${node_alt}"

# Environment for every user and shell: image ENV (Dockerfile), /etc/environment (PAM, ssh), and
# login shells (/etc/profile.d).
env_base_set MISE_DATA_DIR "$MISE_DATA_DIR"
env_base_set COREPACK_HOME "$COREPACK_HOME"
env_base_set COREPACK_ENABLE_DOWNLOAD_PROMPT 0
env_base_set COREPACK_ENABLE_AUTO_PIN 0
env_base_path_prepend "$MISE_DATA_DIR/shims"
cat >/etc/profile.d/wrapt-toolchains.sh <<'PROFILE'
# Toolchains of the thread image (provision.d/20-mise.sh, 25-rust.sh, 35-playwright.sh).
export MISE_DATA_DIR=/opt/mise
export COREPACK_HOME=/opt/corepack
export COREPACK_ENABLE_DOWNLOAD_PROMPT=0
export COREPACK_ENABLE_AUTO_PIN=0
export CARGO_HOME=/opt/cargo
export RUSTUP_HOME=/opt/rustup
export PLAYWRIGHT_BROWSERS_PATH=/opt/wrapt/ms-playwright
case ":$PATH:" in *":/opt/cargo/bin:"*) ;; *) PATH="/opt/cargo/bin:$PATH" ;; esac
case ":$PATH:" in *":/opt/mise/shims:"*) ;; *) PATH="/opt/mise/shims:$PATH" ;; esac
export PATH
PROFILE
chmod 0644 /etc/profile.d/wrapt-toolchains.sh

# Metadata fragment.
# shellcheck disable=SC2016  # jq variables, not shell
image_fragment 20-mise '{tools: {mise: $mise, node: $node, node22: $n22, node24: $n24, npm22: $npm22, npm24: $npm24, pnpm: $pnpm, yarn: $yarn,
    bun: $bun, go: $go, python: $py, python312: $p312, python313: $p313, uv: $uv}}' \
  --arg mise "$(mise --version | grep -oE '^[0-9]+\.[0-9]+\.[0-9]+')" \
  --arg node "$(node --version | tr -d v)" \
  --arg n22 "$(mise exec node@"$node_alt" -- node --version | tr -d v)" \
  --arg n24 "$(mise exec node@"$node_default" -- node --version | tr -d v)" \
  --arg npm22 "$(mise exec node@"$node_alt" -- npm --version)" \
  --arg npm24 "$(mise exec node@"$node_default" -- npm --version)" \
  --arg pnpm "$(cd "$work" && pnpm --version)" --arg yarn "$(cd "$work" && yarn --version)" \
  --arg bun "$(bun --version)" \
  --arg go "$(go version | grep -oE 'go[0-9]+\.[0-9]+(\.[0-9]+)?' | head -1 | sed 's/^go//')" \
  --arg py "$(python3 --version | awk '{print $2}')" \
  --arg p312 "$(mise exec python@"$python_alt" -- python --version | awk '{print $2}')" \
  --arg p313 "$(mise exec python@"$python_default" -- python --version | awk '{print $2}')" \
  --arg uv "$(uv --version | awk '{print $2}')"

# Lean layer: no download caches; the dev user owns the toolchain directories.
rm -rf "$MISE_DATA_DIR/downloads" /root/.cache /root/.local/state/mise
chown -R dev:dev "$MISE_DATA_DIR" "$COREPACK_HOME"
log finished
