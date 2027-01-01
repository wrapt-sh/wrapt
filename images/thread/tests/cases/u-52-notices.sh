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
# The parts inside the programs that ask something of whoever passes them on.
components_md="$(docker exec "$c" cat "$doc/COMPONENTS.md")"
missing=""
while IFS= read -r line; do grep -qF -- "$line" <<<"$components_md" || missing+="$line"$'\n'; done < <(
  jq -r '.components[].parts // [] | .[] | "  - \(.name) \(.version), \(.licence), in "' "$REPO/images/thread/components.json")
t_eq "COMPONENTS.md names every part with its licence" "" "$missing"
while read -r f; do
  case "$f" in licences/*) ;; *) f="components/$f" ;; esac
  t_check "$f is not empty" docker exec "$c" test -s "$doc/$f"
done < <(jq -r '[.components[].parts // [] | .[] | .text, (.alsoText // [])[]] | unique[]' "$REPO/images/thread/components.json")
while read -r id; do
  t_check "components/$id/PARTS.txt has the licences of its parts" docker exec "$c" grep -q '^======== text 1 ========$' "$doc/components/$id/PARTS.txt"
done < <(jq -r '.components[] | select(.partsTexts | not) | .id' "$REPO/images/thread/components.json")
# A Go program says itself what is in it: each part that the list names for one, in this version.
t_eq "the Go programs contain the parts that the list names" "" "$(
  jq -r '.components[] | [.partsFrom // [] | .[] | select(.kind == "go") | .in] as $go | .parts // [] | .[] | . as $p | .in[] | select(IN($go[])) | "\(.) \($p.name) \($p.version)"' "$REPO/images/thread/components.json" |
    docker exec -i "$c" bash -lc 'while read -r program name version; do
      for f in "/usr/bin/$program" "/usr/local/bin/$program" "/usr/libexec/docker/cli-plugins/$program" "/usr/local/libexec/wrapt/$program"; do
        if [ "$(head -c 4 "$f" 2>/dev/null | od -An -c | tr -d " \n")" = "177ELF" ]; then break; fi
      done
      go version -m "$f" | grep -qF "	$name	$version	" || echo "$program: $name $version"
    done')"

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
