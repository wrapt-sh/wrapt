#!/bin/sh
# Corresponding-source collection (OS1c-3, ADR-0114). Runs as root inside an image, in a throwaway
# container: enables deb-src, then downloads `apt-get source --download-only <source>=<version>`
# for every entry of the plan, and writes SOURCES.tsv (file, sha256, size) next to the files.
#
#   sh collect-sources.sh --inventory <tsv> --plan <plan.json|list> --out <dir>
#
# The plan is the JSON of `image-sources.mjs plan-sources` (its "spec" fields) or a plain file of
# `source=version` lines. Any failed download stops the script with a non-zero status.
# A "from" field of the JSON, `source=version snapshot sha256`, is a source that the image's snapshot no longer
# has: only this one comes from the older snapshot, and its .dsc has to have the checksum.
# COLLECT_SKIP_APT_CONFIG=1 leaves the apt sources alone, COLLECT_APT_SOURCES names their folder (tests).
set -eu

inventory=
plan=
out=
while [ $# -gt 0 ]; do
  case "$1" in
    --inventory | --plan | --out)
      [ $# -ge 2 ] || { echo "collect-sources: $1 needs a value" >&2; exit 2; }
      case "$1" in
        --inventory) inventory=$2 ;;
        --plan) plan=$2 ;;
        --out) out=$2 ;;
      esac
      shift 2
      ;;
    *)
      echo "collect-sources: unknown argument $1" >&2
      exit 2
      ;;
  esac
done
[ -n "$plan" ] && [ -n "$out" ] || { echo "usage: collect-sources.sh --inventory <tsv> --plan <file> --out <dir>" >&2; exit 2; }
# All of the plan is read here, before the script goes to the output folder, and a failed read ends it.
text=$(cat "$plan") || { echo "collect-sources: cannot read plan $plan" >&2; exit 2; }
if [ -n "$inventory" ] && [ ! -r "$inventory" ]; then
  echo "collect-sources: cannot read inventory $inventory" >&2
  exit 2
fi

# Every string with this name; none is fine.
strings_of() { printf '%s\n' "$text" | grep -o "\"$1\": *\"[^\"]*\"" | sed 's/^"[a-z]*": *"\(.*\)"$/\1/'; }
older=
case $text in
  "{"*) specs=$(strings_of spec); older=$(strings_of from) ;;
  *) specs=$(printf '%s\n' "$text" | sed '/^[[:space:]]*\(#.*\)\{0,1\}$/d') ;;
esac

enable_deb_src() {
  for f in /etc/apt/sources.list.d/*.sources; do
    [ -f "$f" ] || continue
    if ! grep -q '^Types:.*deb-src' "$f"; then
      sed 's/^Types:[[:space:]]*deb[[:space:]]*$/Types: deb deb-src/' "$f" > "$f.new"
      mv "$f.new" "$f"
    fi
  done
  if [ -f /etc/apt/sources.list ] && ! grep -q '^deb-src ' /etc/apt/sources.list; then
    { cat /etc/apt/sources.list; sed -n 's/^deb /deb-src /p' /etc/apt/sources.list; } > /etc/apt/sources.list.new
    mv /etc/apt/sources.list.new /etc/apt/sources.list
  fi
}

if [ "${COLLECT_SKIP_APT_CONFIG:-0}" != 1 ]; then
  enable_deb_src
fi
apt-get update

mkdir -p "$out"
[ -z "$inventory" ] || cp "$inventory" "$out/image-inventory.tsv"
cd "$out"

if command -v sha256sum > /dev/null 2>&1; then
  hash_of() { sha256sum "$1" | awk '{ print $1 }'; }
else
  hash_of() { shasum -a 256 "$1" | awk '{ print $1 }'; }
fi

for spec in $specs; do
  if ! apt-get source --download-only "$spec"; then
    echo "collect-sources: FAILED to download the source of $spec" >&2
    exit 1
  fi
done

while read -r spec snapshot sha256; do
  [ -n "$spec" ] || continue
  # The image's own settings with the other date, and lists of their own, so that nothing else is found there.
  old=$(mktemp -d)
  chmod 755 "$old"
  mkdir -p "$old/sources" "$old/lists/partial"
  for f in "${COLLECT_APT_SOURCES:-/etc/apt/sources.list.d}"/*.sources; do
    if grep -q '/[0-9]\{8\}T[0-9]\{6\}Z' "$f"; then
      sed "s|/[0-9]\{8\}T[0-9]\{6\}Z|/$snapshot|" "$f" > "$old/sources/${f##*/}"
    fi
  done
  if [ -z "$(ls "$old/sources")" ]; then
    echo "collect-sources: no snapshot is in the settings of apt, so $spec cannot come from $snapshot" >&2
    exit 1
  fi
  set -- -o Dir::Etc::sourcelist=/dev/null -o "Dir::Etc::sourceparts=$old/sources" -o "Dir::State::lists=$old/lists" \
    -o Dir::Cache::pkgcache= -o Dir::Cache::srcpkgcache=
  apt-get "$@" update
  if ! apt-get "$@" source --download-only "$spec"; then
    echo "collect-sources: FAILED to download the source of $spec from $snapshot" >&2
    exit 1
  fi
  version=${spec#*=}
  if [ "$(hash_of "${spec%%=*}_${version#*:}.dsc")" != "$sha256" ]; then
    echo "collect-sources: the source of $spec from $snapshot has another checksum than the plan" >&2
    exit 1
  fi
  rm -rf "$old"
done << OLDER
$older
OLDER

# SOURCES.tsv is excluded from the listing by name.
# shellcheck disable=SC2094
{
  printf 'file\tsha256\tsize\n'
  find . -type f ! -name SOURCES.tsv | sed 's|^\./||' | LC_ALL=C sort | while IFS= read -r f; do
    printf '%s\t%s\t%s\n' "$f" "$(hash_of "$f")" "$(wc -c < "$f" | tr -d ' ')"
  done
} > SOURCES.tsv
echo "collect-sources: wrote $(pwd)/SOURCES.tsv"
