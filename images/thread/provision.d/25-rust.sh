#!/usr/bin/env bash
# 25-rust: rustup with the pinned stable toolchain (profile minimal, clippy, rustfmt), cargo-binstall
# (pinned, sha256) and sqlx-cli, all system-wide under /opt/cargo and /opt/rustup, owned by dev.
set -euo pipefail
# shellcheck source=../lib/common.sh
source "$(dirname "$0")/../lib/common.sh"

a="$(arch)"
case "$a" in arm64) triple=aarch64-unknown-linux-gnu ;; amd64) triple=x86_64-unknown-linux-gnu ;; esac
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

install -d -m 0755 "$CARGO_HOME" "$RUSTUP_HOME"
rv="$(version tools.rustup-init.version)"
toolchain="$(version rust.toolchain)"
fetch "https://static.rust-lang.org/rustup/archive/${rv}/${triple}/rustup-init" "$(tool_sha256 rustup-init)" "$work/rustup-init"
chmod 0755 "$work/rustup-init"
"$work/rustup-init" -y --no-modify-path --profile minimal --default-toolchain "$toolchain" -c clippy -c rustfmt

bv="$(version tools.cargo-binstall.version)"
fetch "https://github.com/cargo-bins/cargo-binstall/releases/download/v${bv}/cargo-binstall-${triple}.tgz" "$(tool_sha256 cargo-binstall)" "$work/binstall.tgz"
tar -xzf "$work/binstall.tgz" -C "$CARGO_HOME/bin" cargo-binstall
chmod 0755 "$CARGO_HOME/bin/cargo-binstall"

# sqlx-cli: no signed prebuilt binary exists, so build it from crates.io (cargo checks the registry
# checksums; --locked uses the crate's own lockfile). MySQL support is left out.
sv="$(version rust.sqlx_cli)"
CARGO_TARGET_DIR="$work/target" cargo install --locked --root "$CARGO_HOME" "sqlx-cli@${sv}" \
  --no-default-features --features postgres,sqlite,native-tls,completions,sqlx-toml
rm -rf "$CARGO_HOME/registry" "$CARGO_HOME/git" "$work/target"

# Self-check.
rustc --version
cargo --version
cargo clippy --version
cargo fmt --version
cargo binstall -V
sqlx --version

env_base_set CARGO_HOME "$CARGO_HOME"
env_base_set RUSTUP_HOME "$RUSTUP_HOME"
env_base_path_prepend "$CARGO_HOME/bin"
# The shims must stay first.
env_base_path_prepend "$MISE_DATA_DIR/shims"

# shellcheck disable=SC2016  # jq variables, not shell
image_fragment 25-rust '{tools: {rustc: $rustc, cargo: $cargo, clippy: $clippy, rustfmt: $rustfmt, rustup: $rustup,
    cargo_binstall: $binstall, sqlx_cli: $sqlx}}' \
  --arg rustc "$(rustc --version | awk '{print $2}')" \
  --arg cargo "$(cargo --version | awk '{print $2}')" \
  --arg clippy "$(cargo clippy --version | awk '{print $2}')" \
  --arg rustfmt "$(rustfmt --version | awk '{print $2}' | sed 's/-.*//')" \
  --arg rustup "$(rustup --version 2>/dev/null | awk '{print $2}')" \
  --arg binstall "$(cargo binstall -V)" \
  --arg sqlx "$(sqlx --version | awk '{print $2}')"

chown -R dev:dev "$CARGO_HOME" "$RUSTUP_HOME"
rm -rf /root/.cargo /root/.rustup /root/.cache
log finished
