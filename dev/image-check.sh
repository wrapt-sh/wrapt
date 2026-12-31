#!/usr/bin/env bash
# Lists what is inside an image we publish and fails when a part of a plugin is in it (ADR-0135):
# the files of a container that is never started go to `cargo xtask image-check`.
# Usage: dev/image-check.sh <wrapt|wrapt-web|wrapt-thread> <image reference>...
# Each reference is checked for every processor it has; an image that is only on this computer has
# one. PULL=0 does not ask a registry.
set -euo pipefail

name="${1:?usage: dev/image-check.sh <wrapt|wrapt-web|wrapt-thread> <image reference>...}"
shift
[ "$#" -gt 0 ] || { echo "usage: dev/image-check.sh <wrapt|wrapt-web|wrapt-thread> <image reference>..." >&2; exit 2; }

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
tmp="$(mktemp -d)"
container=""
cleanup() {
  if [ -n "$container" ]; then docker rm -f "$container" >/dev/null 2>&1 || true; fi
  rm -rf "$tmp"
}
trap cleanup EXIT

check() { # <reference> [<platform>]
  local platform=()
  [ -z "${2:-}" ] || platform=(--platform "$2")
  # The command is never run; an image without one of its own needs a name here.
  container="$(docker create ${platform[@]+"${platform[@]}"} "$1" /never-started)"
  docker export -o "$tmp/files.tar" "$container"
  docker rm "$container" >/dev/null
  container=""
  echo "== $1${2:+ ($2)}"
  (cd "$root" && cargo xtask image-check --image "$name" "$tmp/files.tar")
}

for ref in "$@"; do
  if [ "${PULL:-1}" = 0 ]; then
    check "$ref"
    continue
  fi
  # A reference with one processor has no list; `docker pull` then takes the one there is.
  platforms="$(docker buildx imagetools inspect --format '{{range .Manifest.Manifests}}{{if ne .Platform.OS "unknown"}}{{.Platform.OS}}/{{.Platform.Architecture}}{{"\n"}}{{end}}{{end}}' "$ref" 2>/dev/null || true)"
  if [ -z "$platforms" ]; then
    docker pull -q "$ref" >/dev/null
    check "$ref"
    continue
  fi
  for platform in $platforms; do
    docker pull -q --platform "$platform" "$ref" >/dev/null
    check "$ref" "$platform"
  done
done
