#!/usr/bin/env bash
# 96-notices: licence notices, the package inventory and the components list under
# /usr/share/doc/wrapt (OS1c-3, ADR-0114). Inputs are staged by the Dockerfile in
# $WRAPT_LIB_DIR/notices-src; nothing here needs the build context.
set -euo pipefail
# shellcheck source=../lib/common.sh
source "$(dirname "$0")/../lib/common.sh"

src="$WRAPT_LIB_DIR/notices-src"
doc=/usr/share/doc/wrapt
components="$src/components.json"

[ -d "$src" ] || die "$src is missing: the Dockerfile stages the notice inputs there"
install -d -m 0755 "$doc" "$doc/notices" "$doc/components"

for f in LICENSE NOTICE THIRD_PARTY_NOTICES.md; do
  install -m 0644 "$src/$f" "$doc/$f"
done
install -m 0644 "$src/cli.md" "$doc/notices/cli.md"
install -m 0644 "$src/threadd.md" "$doc/notices/threadd.md"

# Company layers (images/thread/layers/<name>/components.json, staged in $WRAPT_LIB_DIR/layers): the
# entries of a layer join the list only when the layer's tool (`harnessTool`) is installed, which the image
# fragment 50-harness-tools records. Their version is the installed tool's version, or, with `versionKey`, the
# value of that key in the layer's own versions.toml (an SDK installed by the layer hook, OS7d-3b).
merged="$(mktemp)"
trap 'rm -f "$merged"' EXIT
installed="$(jq -c '.harness_tools // []' "${WRAPT_IMAGE_D:-/etc/wrapt/image.d}/50-harness-tools.json" 2>/dev/null || echo '[]')"
# The image fragments present: a layer component with `installedFragment` (a layer without a downloaded tool of its own,
# the browsers layer, OS1c-4) joins when that fragment exists, with `versionFrom: base` taking its version from the
# base versions.toml instead of the layer's.
fragments="$(find "${WRAPT_IMAGE_D:-/etc/wrapt/image.d}" -maxdepth 1 -name '*.json' -exec basename {} .json \; 2>/dev/null | jq -R . | jq -sc . || echo '[]')"
extra='[]'
for lc in "$WRAPT_LIB_DIR"/layers/*/components.json; do
  [ -f "$lc" ] || continue
  layer_versions="$(dirname "$lc")/versions.toml"
  # Resolve `versionKey` entries first (only for layers whose tool is installed), then the generic step.
  resolved='{}'
  while IFS=$'\t' read -r key from; do
    [ -n "$key" ] || continue
    if [ "$from" = base ]; then v="$(version "$key")"; else v="$(VERSIONS_TOML="$layer_versions" version "$key")"; fi
    resolved="$(jq -c --arg k "$key" --arg v "$v" '. + {($k): $v}' <<<"$resolved")"
  done < <(jq -r '.components[] | select(.versionKey != null) | [.versionKey, (.versionFrom // "layer")] | @tsv' "$lc")
  extra="$(jq -c --argjson prev "$extra" --argjson inst "$installed" --argjson res "$resolved" --argjson frags "$fragments" \
    '$prev + [.components[] | . as $c
      | if $c.installedFragment != null then
          select($frags | index($c.installedFragment) != null) | del(.installedFragment, .versionFrom, .versionKey) | . + {version: $res[$c.versionKey]}
        else
          ($inst | map(select(.id == $c.harnessTool)) | .[0]) as $t | select($t != null)
          | (if $c.versionKey != null then del(.versionKey) | . + {version: $res[$c.versionKey]} else . + {version: $t.version} end)
        end]' "$lc")"
done
jq --argjson extra "$extra" '.components += $extra' "$components" >"$merged"
components="$merged"

# One line per installed package: source package, source version, licence tokens.
sh "$src/image-inventory.sh" >"$doc/image-inventory.tsv"
[ -s "$doc/image-inventory.tsv" ] || die "image-inventory.sh produced no inventory"
chmod 0644 "$doc/image-inventory.tsv"

cat >"$doc/SOURCE-NOTICE.txt" <<'TXT'
Source code notice

This image contains unmodified packages of Ubuntu and of Docker's own repository.
image-inventory.tsv in this directory lists each with its source package, source
version and licences. COMPONENTS.md lists Docker and what does not come from a
package (tools, toolchains, agents) with its licence and where its source is.
Some of these programs contain parts under the MPL, the LGPL or a similar
licence. COMPONENTS.md names each part, its version, its licence and the
address of its source. The licence texts are in licences/ and components/,
or where COMPONENTS.md says. For a part without a text of its own there is its
name, its licence and its address.

The corresponding source of the GPL, LGPL and other copyleft packages, and of
these parts (in the directory parts/), is published next to the image, under
the same version with the ending -source:

  ghcr.io/wrapt-sh/wrapt-thread:<version>-source

<version> is "version" in /etc/wrapt/image.json, without "wrapt-".

Some programs are not in the image that we publish. A computer that adds them
downloads them from their makers: Claude Code, OpenCode, Bun, cargo-binstall and
the browsers of Playwright. Where they are installed, COMPONENTS.md lists them.

Each package keeps its own copyright and licence notice in
/usr/share/doc/<package>/copyright.
TXT
chmod 0644 "$doc/SOURCE-NOTICE.txt"

# Licence texts of the components: components/<id>/ next to COMPONENTS.md. Those that many parts share: licences/.
install -d -m 0755 "$doc/licences"
install -m 0644 "$src"/third-party/licences/* "$doc/licences/"
while IFS= read -r id; do
  if [ -d "$src/third-party/$id" ]; then
    install -d -m 0755 "$doc/components/$id"
    cp -a "$src/third-party/$id/." "$doc/components/$id/"
    chmod -R u=rwX,go=rX "$doc/components/$id"
  fi
done < <(jq -r '.components[] | select((.copyleft // "") != "proprietary") | .id' "$components")

# COMPONENTS.md: one section per component, version resolved from versions.toml.
{
  printf '# Components of the thread image\n\n'
  printf 'Components that do not come from the distribution packages (those are in image-inventory.tsv).\n'
  printf 'Licence texts are in components/<id>/.\n'
  jq -c '.components[]' "$components" | while IFS= read -r c; do
    if [ "$(jq -r '.version // empty' <<<"$c")" ]; then
      ver="$(jq -r '.version' <<<"$c")"
    else
      key="$(jq -r '.versionKey' <<<"$c")"
      ver="$(version "$key")" || die "versions.toml has no key $key"
    fi
    printf '\n## %s\n\n' "$(jq -r '.name' <<<"$c")"
    printf -- '- Id: %s\n- Version: %s\n' "$(jq -r '.id' <<<"$c")" "${ver//$'\n'/, }"
    jq -r '.alsoKeys // [] | .[]' <<<"$c" | while IFS= read -r k; do
      printf -- '- Version (%s): %s\n' "$k" "$(version "$k" | paste -sd, -)"
    done
    printf -- '- Licence: %s\n- Copyleft: %s\n' "$(jq -r '.licence' <<<"$c")" "$(jq -r 'if .copyleft == "none" and (.parts // []) != [] then "only in the parts below" else .copyleft end' <<<"$c")"
    jq -r '"- Upstream: " + (.upstream // "n/a")' <<<"$c"
    if [ "$(jq -r '.excludedFromPublication // false' <<<"$c")" = true ]; then
      printf -- '- Excluded from publication: yes (proprietary; no licence text is shipped)\n'
    fi
    if [ "$(jq -r '.blocked // false' <<<"$c")" = true ]; then
      printf -- '- Blocked for publication: yes (source delivery is an open item, OS1c-4)\n'
    fi
    if [ "$(jq -r '(.licenceFiles // []) | length' <<<"$c")" -gt 0 ]; then
      printf -- '- Licence texts: components/%s/\n' "$(jq -r '.id' <<<"$c")"
    fi
    jq -r 'if .partsReviewed then "- Licences of all its parts: " + (.partsTexts // "components/\(.id)/PARTS.txt") else empty end' <<<"$c"
    jq -r 'def path: if startswith("licences/") then . else "components/" + . end;
      if (.parts // []) == [] then empty else
        "- Contains these parts with terms of their own, each with its source and licence text:",
        (.parts[] | "  - \(.name) \(.version), \(.licence), in \(.in | join(", ")): "
          + (if .apt then "Ubuntu source package \(.apt)" else .url end)
          + " (\([.text] + (.alsoText // []) | map(path) | join(", ")))"
          + (if .note then ". " + .note else "" end))
      end' <<<"$c"
  done
} >"$doc/COMPONENTS.md"
chmod 0644 "$doc/COMPONENTS.md"

log "notices installed under $doc ($(wc -l <"$doc/image-inventory.tsv") inventory lines)"
