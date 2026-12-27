#!/bin/sh
# Image package inventory (OS1c-3, ADR-0114): one line per installed Debian/Ubuntu package with
# its source package, source version and licence tokens read from its copyright file.
#
#   sh image-inventory.sh > image-inventory.tsv
#
# Output: sorted TSV, header package, version, arch, source, source_version, licences.
# Licences are unique, sorted and joined by ";": DEP-5 `License:` values, references to
# /usr/share/common-licenses/<NAME>, and (only when the file names no licence otherwise) free text
# mentioning the GNU (Lesser) General Public License as "GPL (text)" / "LGPL (text)". No copyright
# file, or nothing recognised: "unknown".
# Test overrides: INVENTORY_PACKAGES (a file in place of the dpkg-query output), INVENTORY_DOC_DIR.
set -eu

DOC_DIR=${INVENTORY_DOC_DIR:-/usr/share/doc}
TAB=$(printf '\t')

licences_for() {
  copyright="$DOC_DIR/$1/copyright"
  if [ ! -r "$copyright" ]; then
    echo unknown
    return
  fi
  found=$(awk '
    function emit(t) {
      gsub(/^[ \t(,]+|[ \t),.]+$/, "", t)
      if (t != "") print t
    }
    /^License:[ \t]*/ {
      v = $0
      sub(/^License:[ \t]*/, "", v)
      gsub(/ with .*$/, "", v)
      gsub(/[ \t]+(and|or)[ \t]+/, "\n", v)
      gsub(/,/, "\n", v)
      n = split(v, parts, "\n")
      for (i = 1; i <= n; i++) {
        t = parts[i]
        gsub(/^[ \t(]+|[ \t)]+$/, "", t)
        if (t != "") { print t; dep5 = 1 }
      }
    }
    {
      line = $0
      while (match(line, /\/usr\/share\/common-licenses\/[A-Za-z0-9._+-]+/)) {
        name = substr(line, RSTART, RLENGTH)
        sub(/.*\//, "", name)
        sub(/[.]+$/, "", name)
        emit(name)
        line = substr(line, RSTART + RLENGTH)
      }
      if ($0 ~ /Lesser General Public|Library General Public/) lgpltext = 1
      else if ($0 ~ /GNU General Public/) gpltext = 1
    }
    END {
      if (!dep5) {
        if (gpltext) print "GPL (text)"
        if (lgpltext) print "LGPL (text)"
      }
    }
  ' "$copyright" | LC_ALL=C sort -u | awk 'NR > 1 { printf ";" } { printf "%s", $0 } END { print "" }')
  if [ -n "$found" ]; then echo "$found"; else echo unknown; fi
}

RAW=$(mktemp)
trap 'rm -f "$RAW"' EXIT

if [ -n "${INVENTORY_PACKAGES:-}" ]; then
  if ! cat "$INVENTORY_PACKAGES" > "$RAW"; then
    echo "image-inventory: cannot read the package list $INVENTORY_PACKAGES" >&2
    exit 1
  fi
elif ! dpkg-query -W -f '${Package}\t${Version}\t${Architecture}\t${source:Package}\t${source:Version}\n' > "$RAW"; then
  echo "image-inventory: dpkg-query failed" >&2
  exit 1
fi

if ! awk -F '\t' 'NF >= 3 { found = 1 } END { exit !found }' "$RAW"; then
  echo "image-inventory: no packages found" >&2
  exit 1
fi

printf 'package\tversion\tarch\tsource\tsource_version\tlicences\n'

awk -F '\t' 'NF >= 3 {
    if ($4 == "") $4 = $1
    if ($5 == "") $5 = $2
    print $1 "\t" $2 "\t" $3 "\t" $4 "\t" $5
  }' "$RAW" | while IFS="$TAB" read -r pkg ver arch src srcver; do
  [ -n "$pkg" ] || continue
  printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$pkg" "$ver" "$arch" "$src" "$srcver" "$(licences_for "$pkg")"
done | LC_ALL=C sort
