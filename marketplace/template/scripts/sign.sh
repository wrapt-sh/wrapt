#!/bin/sh
# Sign the marketplace index with an SSH key (ADR-0115 section 5, plan D1).
#
#   scripts/sign.sh <private-key> [index]
#
# Writes <index>.sig next to the index. The namespace is fixed: wrapt verifies with
# `ssh-keygen -Y verify -n wrapt-marketplace`. Commit the .sig with the index.
set -eu

key=${1:?usage: sign.sh <private-key> [index]}
index=${2:-wrapt-marketplace.json}

command -v ssh-keygen >/dev/null 2>&1 || { echo "ssh-keygen is required" >&2; exit 1; }
[ -f "$index" ] || { echo "no such index: $index" >&2; exit 1; }

rm -f "$index.sig"
ssh-keygen -Y sign -f "$key" -n wrapt-marketplace "$index"
echo "wrote $index.sig"
