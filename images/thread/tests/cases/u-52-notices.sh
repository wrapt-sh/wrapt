#!/usr/bin/env bash
# u-52-notices: licence notices, package inventory and component texts in the image (OS1c-3, ADR-0114),
# and the inventory against the reviewed copyleft allowlist (dev/licences/images.json).
# shellcheck source=../lib.sh
# shellcheck disable=SC2016  # single-quoted scripts run inside the container
source "$(dirname "$0")/../lib.sh"

c="$(u_start notices)" || { t_fail "start container"; t_done; }
doc=/usr/share/doc/wrapt
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../../.." && pwd)"

for f in LICENSE NOTICE THIRD_PARTY_NOTICES.md notices/cli.md notices/threadd.md image-inventory.tsv SOURCE-NOTICE.txt COMPONENTS.md; do
  t_check "$doc/$f exists and is not empty" docker exec "$c" test -s "$doc/$f"
done
t_eq "image-inventory.tsv has the header" $'package\tversion\tarch\tsource\tsource_version\tlicences' "$(docker exec "$c" head -n 1 "$doc/image-inventory.tsv")"
t_check "image-inventory.tsv lists packages" docker exec "$c" sh -c "[ \"\$(wc -l < $doc/image-inventory.tsv)\" -gt 100 ]"
t_check "SOURCE-NOTICE.txt says where the source is" docker exec "$c" grep -q '^  ghcr.io/wrapt-sh/wrapt-thread:<version>-source$' "$doc/SOURCE-NOTICE.txt"
t_fails "SOURCE-NOTICE.txt does not call the image unpublished" docker exec "$c" grep -q 'not published' "$doc/SOURCE-NOTICE.txt"
# A note that says that a text is a stand-in: such an image must not be published.
t_eq "every licence text is the one of the pinned version" "" "$(docker exec "$c" sh -c \
  "jq -r '.components[] | select((.note // \"\") | test(\"could not be read|NOT the verbatim|is the standard|copied from the|SPDX copy\")) | .id' /usr/local/lib/wrapt/notices-src/components.json")"

# Every non-proprietary component has its licence texts, as the components list names them.
while IFS=$'\t' read -r id files; do
  t_check "components/$id/ exists" docker exec "$c" test -d "$doc/components/$id"
  for f in $files; do
    t_check "components/$id/$(basename "$f") is not empty" docker exec "$c" test -s "$doc/components/$id/$(basename "$f")"
  done
  t_check "COMPONENTS.md names $id" docker exec "$c" grep -q "^- Id: $id\$" "$doc/COMPONENTS.md"
done < <(
  jq -r '.components[] | select(.copyleft != "proprietary") | [.id, (.licenceFiles // [] | join(" "))] | @tsv' "$REPO/images/thread/components.json"
  # The components of a layer join the list only when the layer is installed (image.json records its programs).
  for layer in browsers:chromium upstream:bun; do
    if docker exec "$c" jq -e ".tools.${layer#*:}" /etc/wrapt/image.json >/dev/null 2>&1; then
      jq -r '.components[] | [.id, (.licenceFiles // [] | join(" "))] | @tsv' "$REPO/images/thread/layers/${layer%:*}/components.json"
    fi
  done
)
while read -r id; do
  t_check "excluded component $id is marked in COMPONENTS.md" docker exec "$c" grep -q 'Excluded from publication: yes' "$doc/COMPONENTS.md"
done < <(jq -r '.components[] | select(.excludedFromPublication == true) | .id' "$REPO/images/thread/components.json")

# The inventory against the allowlist, and the files, with the repository's checker.
if ! command -v node >/dev/null 2>&1; then
  t_fail "node is needed to run dev/licences/image-sources.mjs on the extracted notices (install node on this runner)"
else
  tmp="$(mktemp -d)"
  trap 'rm -rf "$tmp"' EXIT
  if docker cp "$c:$doc/." "$tmp/"; then
    if out="$(node "$REPO/dev/licences/image-sources.mjs" check-files --image wrapt-thread --root "$tmp" 2>&1)"; then
      t_ok "check-files wrapt-thread"
    else t_fail "check-files wrapt-thread" "$out"; fi
    if out="$(node "$REPO/dev/licences/image-sources.mjs" check-inventory --image wrapt-thread --inventory "$tmp/image-inventory.tsv" 2>&1)"; then
      t_ok "check-inventory wrapt-thread (allowlist review)"
    else
      t_fail "check-inventory wrapt-thread" "$out"
      # t_evidence shortens long output; the allowlist review needs every finding in the log.
      printf '%s\n' "$out" | sed 's/^/  | /'
    fi
  else
    t_fail "docker cp of $doc"
  fi
fi

t_done
