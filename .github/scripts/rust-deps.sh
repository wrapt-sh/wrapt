#!/usr/bin/env bash
# Compile every third-party crate that the CI jobs need and leave only those in target/ (plan
# 2026-12-24-ci-cost, D12). rust-deps.yml saves the result; .github/actions/rust-deps restores it.
# This file is part of the entry's key: a change here makes a new entry.
#
# cargo has no command for "dependencies only". Our own crates are built too and removed: cargo
# compares their files by date, and a checkout makes every file new.
set -euo pipefail

# Metadata of every crate, for Clippy.
cargo clippy --workspace --all-targets --locked
# Code of every crate, dev-dependencies included. --lib and --bins leave out the large test binaries.
cargo test --no-run --workspace --lib --bins --locked
# The version is that of the `db` job.
cargo install --locked sqlx-cli@0.9.0 --no-default-features --features postgres,rustls,sqlx-toml --root target/tools

# The 16 hex digits that cargo adds to a name. Without them `web`, a test target of ours, would also
# match `web-sys`.
hash=$(printf '[0-9a-f]%.0s' {1..16})
rm -rf target/debug/incremental target/debug/examples target/nextest target/tmp
cargo metadata --no-deps --format-version 1 --locked \
  | jq -r '.packages[] | .name, .targets[].name' | sort -u \
  | while read -r name; do
      file=${name//-/_}
      # shellcheck disable=SC2086 # $hash is a pattern
      rm -rf target/debug/.fingerprint/"$name"-$hash target/debug/build/"$name"-$hash \
        target/debug/deps/"$name"-$hash* target/debug/deps/"$file"-$hash* target/debug/deps/lib"$file"-$hash*
    done
find target/debug -maxdepth 1 -type f -delete
du -sh target target/debug/* target/tools
