#!/usr/bin/env bash
# Makes the package of one of our plugins for this computer: builds its program and its screens,
# puts them next to what crates/plugins/<id>/package has, and packs the folder.
# Usage: dev/pack-plugin.sh <id> [folder for the package]   (default target/packages)
# PROFILE=dev builds the program faster and larger.
set -euo pipefail

id="${1:?usage: dev/pack-plugin.sh <id> [folder for the package]}"
cd "$(dirname "${BASH_SOURCE[0]}")/.."
package="crates/plugins/$id/package"
[ -f "$package/wrapt-plugin.json" ] || { echo "there is no $package" >&2; exit 2; }
out="${2:-target/packages}"
profile="${PROFILE:-release}"
program="wrapt-plugin-$id"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cp -R "$package/." "$work"

cargo build --locked --profile "$profile" -p "$program" --bin "$program"
mkdir -p "$work/bin" "$out"
# The folder of the profile `dev` is called debug.
cp "${CARGO_TARGET_DIR:-target}/${profile/#dev/debug}/$program" "$work/bin/"
pnpm --silent --filter web build:plugin "$id" "$work/web"

cargo run --quiet --locked -p wrapt-cli --bin wrapt -- plugin pack "$work" --out "$out" --first-party
