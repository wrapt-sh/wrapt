#!/usr/bin/env bash
# collect-sources.sh <folder>: downloads the source of what is in the thread image and asks for it by its licence: the
# Ubuntu packages, and the parts inside other programs that components.json names. Once for all processors
# (thread-image.yml publishes the result next to the image).
#   <folder>/<arch>/inventory.tsv   the image's /usr/share/doc/wrapt/image-inventory.tsv
#   <folder>/<arch>/apt.tar         its apt settings, which name the snapshot the packages are from
#   <folder>/plan.json, <folder>/sources   the result
# Fails when a source cannot be found. Whether every licence was reviewed is `image-sources.mjs check-inventory`.
# Needs docker and node.
set -euo pipefail

work="$(cd "${1:?usage: collect-sources.sh <folder>}" && pwd)"
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
base="$(VERSIONS_TOML="$root/images/thread/versions.toml" bash -c 'source "$1" && version image.base' _ "$root/images/thread/lib/common.sh")"

inventories=()
for file in "$work"/*/inventory.tsv; do
  arch="$(basename "$(dirname "$file")")"
  inventories+=(--inventory "$arch=$file")
  apt="$work/$arch/apt.tar"
done
node "$root/dev/licences/image-sources.mjs" plan-sources --image wrapt-thread "${inventories[@]}" \
  --components "$root/images/thread/components.json" >"$work/plan.json"
rm -rf "$work/sources" "$work/files"
node "$root/dev/licences/parts.mjs" collect --plan "$work/plan.json" --out "$work/files"

container="$(docker create -i "$base" sh)"
trap 'docker rm -f "$container" >/dev/null' EXIT
docker start "$container" >/dev/null
docker exec "$container" sh -c 'rm -rf /etc/apt/sources.list /etc/apt/sources.list.d/* && mkdir /work'
docker exec -i "$container" tar -xf - -C /etc/apt <"$apt"
docker cp -q "$root/dev/licences/collect-sources.sh" "$container:/work/"
docker cp -q "$work/plan.json" "$container:/work/"
docker cp -q "$work/files" "$container:/work/sources" # before the packages, so that SOURCES.tsv lists both
# The base image has no CA bundle and the snapshot only serves https, as in 00-base.sh: apt still checks every file
# against Ubuntu's signature.
docker exec "$container" sh -c '
  printf "Acquire::https::Verify-Peer \"false\";\nAcquire::https::Verify-Host \"false\";\n" >/etc/apt/apt.conf.d/99-no-ca
  sh /work/collect-sources.sh --plan /work/plan.json --out /work/sources'
for file in "$work"/*/inventory.tsv; do
  docker cp -q "$file" "$container:/work/sources/image-inventory-$(basename "$(dirname "$file")").tsv"
done
docker cp -q "$container:/work/sources" "$work/sources"
echo "collect-sources: $(find "$work/sources" -name '*.dsc' | wc -l | tr -d ' ') source packages, $(find "$work/sources/parts" -type f | wc -l | tr -d ' ') archives of parts, $(du -sm "$work/sources" | cut -f1) MB"
