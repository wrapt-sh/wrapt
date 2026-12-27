#!/usr/bin/env bash
# Remove this package's Docker leftovers and nothing else (plan D5).
#
#   clean.sh              remove wrapt-thread:* images, wrapt-thread-test-* containers,
#                         networks and volumes, and this package's build-cache records
#   clean.sh --dangling   keep the current wrapt-thread:* tags; remove dangling wrapt-thread
#                         images (untagged by a rebuild) and this package's build-cache records
#
# Build-cache records are this package's when their description contains /usr/local/lib/wrapt/
# (every COPY and RUN of the image stage names that path), the wrapt-cli stage's cargo commands
# (-p wrapt-threadd) or a wrapt-thread- cache id (older builds). Anything else in the cache, and
# any other image, container, volume or network, is left alone.
set -euo pipefail

mode=all
case "${1:-}" in
  "") ;;
  --dangling) mode=dangling ;;
  *) echo "usage: clean.sh [--dangling]" >&2; exit 2 ;;
esac

rm_all() { # <list of ids> <docker rm command words...>
  local ids="$1"
  shift
  # shellcheck disable=SC2086
  [ -z "$ids" ] || "$@" $ids >/dev/null
}

if [ "$mode" = all ]; then
  rm_all "$(docker ps -aq --filter 'name=^wrapt-thread-test-')" docker rm -fv
  rm_all "$(docker volume ls -q --filter 'name=^wrapt-thread-test-')" docker volume rm -f
  rm_all "$(docker network ls -q --filter 'name=^wrapt-thread-test-')" docker network rm
  rm_all "$(docker image ls --format '{{.Repository}}:{{.Tag}}' --filter 'reference=wrapt-thread:*')" docker image rm
fi
# Images left without a tag by rebuilds of this package (identified by the image label).
rm_all "$(docker image ls -q --filter dangling=true --filter 'label=org.opencontainers.image.title=wrapt-thread')" docker image rm

# Build cache records of this package, one prune per record id.
ids="$(docker buildx du --verbose --filter 'description~=(/usr/local/lib/wrapt/|-p wrapt-threadd|wrapt-thread-)' 2>/dev/null |
  awk '/^ID:/ {gsub(/\*$/, "", $2); print $2}' | sort -u || true)"
count=0
for id in $ids; do
  if docker builder prune -f --filter "id=$id" >/dev/null 2>&1; then count=$((count + 1)); fi
done
echo "clean.sh: mode $mode, removed $count build-cache record(s) of this package"
