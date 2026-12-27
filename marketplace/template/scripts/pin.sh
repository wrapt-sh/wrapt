#!/bin/sh
# Print the commit and archive hash to put in a version entry (plan D3).
#
#   scripts/pin.sh <plugin-repo> --tag v1.0.0 [--subdir path]
#   scripts/pin.sh <plugin-repo> --commit <sha> [--subdir path]
#
# Runs `cargo xtask marketplace-pin` in a Wrapt checkout: set WRAPT_DIR to it
# (default: the current directory).
set -eu

repo=$(cd "${1:?usage: pin.sh <plugin-repo> --tag <tag> | --commit <sha> [--subdir <dir>]}" && pwd)
shift

root=${WRAPT_DIR:-.}
cd "$root"
exec cargo xtask marketplace-pin --repo "$repo" "$@"
