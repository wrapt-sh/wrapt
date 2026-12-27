#!/usr/bin/env bash
# Link with the lld of the pinned Rust toolchain on Arm Linux.
#
# On x64 Linux rustc uses this lld by default. On Arm it uses GNU ld, which needs so much memory for
# the wrapt-app test binaries that the 8 GB runner is lost in the middle of the build (run
# 51821794499, legs app-1 and app-3). With lld two parallel links left 2.6 GB available.
#
# Run after the toolchain is installed and before the first cargo build. Every job that shares the
# compile cache runs it: the flags are part of the cache key.
set -euo pipefail

target=aarch64-unknown-linux-gnu
if [ "$(rustc -vV | sed -n 's/^host: //p')" != "$target" ]; then
  echo "Not $target: rustc's default linker stays."
  exit 0
fi

lld="$(rustc --print sysroot)/lib/rustlib/$target/bin/gcc-ld"
if [ ! -x "$lld/ld.lld" ]; then
  echo "::error::the Rust toolchain has no $lld/ld.lld"
  exit 1
fi
echo "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS=-Clink-arg=-B$lld -Clink-arg=-fuse-ld=lld" >> "$GITHUB_ENV"
echo "Linking with $("$lld/ld.lld" --version 2>/dev/null || echo "$lld/ld.lld")"
