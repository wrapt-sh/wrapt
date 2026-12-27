#!/bin/sh
# Corresponding-source collection (OS1c-3, ADR-0114). Runs as root inside an image, in a throwaway
# container: enables deb-src, then downloads `apt-get source --download-only <source>=<version>`
# for every entry of the plan, and writes SOURCES.tsv (file, sha256, size) next to the files.
#
#   sh collect-sources.sh --inventory <tsv> --plan <plan.json|list> --out <dir>
#
# The plan is the JSON of `image-sources.mjs plan-sources` (its "spec" fields) or a plain file of
# `source=version` lines. Any failed download stops the script with a non-zero status.
# COLLECT_SKIP_APT_CONFIG=1 leaves the apt sources alone (tests).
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
[ -r "$plan" ] || { echo "collect-sources: cannot read plan $plan" >&2; exit 2; }
if [ -n "$inventory" ] && [ ! -r "$inventory" ]; then
  echo "collect-sources: cannot read inventory $inventory" >&2
  exit 2
fi

specs=$(
  if [ "$(head -c 1 "$plan")" = "{" ]; then
    grep -o '"spec": *"[^"]*"' "$plan" | sed 's/^"spec": *"\(.*\)"$/\1/'
  else
    grep -v '^[[:space:]]*\(#.*\)\{0,1\}$' "$plan" || true
  fi
)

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
cd "$out"
[ -z "$inventory" ] || cp "$inventory" image-inventory.tsv

for spec in $specs; do
  if ! apt-get source --download-only "$spec"; then
    echo "collect-sources: FAILED to download the source of $spec" >&2
    exit 1
  fi
done

if command -v sha256sum > /dev/null 2>&1; then
  hash_of() { sha256sum "$1" | awk '{ print $1 }'; }
else
  hash_of() { shasum -a 256 "$1" | awk '{ print $1 }'; }
fi

# SOURCES.tsv is excluded from the listing by name.
# shellcheck disable=SC2094
{
  printf 'file\tsha256\tsize\n'
  find . -type f ! -name SOURCES.tsv | sed 's|^\./||' | LC_ALL=C sort | while IFS= read -r f; do
    printf '%s\t%s\t%s\n' "$f" "$(hash_of "$f")" "$(wc -c < "$f" | tr -d ' ')"
  done
} > SOURCES.tsv
echo "collect-sources: wrote $(pwd)/SOURCES.tsv"
