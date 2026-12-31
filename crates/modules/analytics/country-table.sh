#!/bin/sh
# The country table of the visits collector (ADR-0133), a part of Web Analytics: no release of Wrapt
# contains it, and it goes with that plugin (ADR-0135). The script fetches "IP to Country Lite" by DB-IP
# (https://db-ip.com, CC BY 4.0, renewed monthly) and puts it into a folder as country.mmdb, a
# file in MaxMind format. The table of a month appears on its first days: until then the table of
# the month before is taken.
# Usage: country-table.sh <folder>
#   COUNTRY_TABLE_MONTH  the month, YYYY-MM. A release has to name it; otherwise it is this month.
#   HARNESS_RELEASE      the version of a release, which fails without a table. With `dev` (the
#                        default) the build goes on with an empty folder and a warning: the server
#                        then knows no visitor's country.
# Needs curl, gzip and mmdblookup.
set -eu

out="${1:?usage: country-table.sh <folder>}"
month="${COUNTRY_TABLE_MONTH:-}"
release="${HARNESS_RELEASE:-dev}"

if [ -z "$month" ]; then
  if [ "$release" != dev ]; then
    echo "country table: a release build names the month: --build-arg COUNTRY_TABLE_MONTH=\$(date -u +%Y-%m)" >&2
    exit 1
  fi
  month="$(date -u +%Y-%m)"
fi
case "$month" in
  [0-9][0-9][0-9][0-9]-0[1-9] | [0-9][0-9][0-9][0-9]-1[0-2]) ;;
  *) echo "country table: COUNTRY_TABLE_MONTH is '$month', not YYYY-MM" >&2; exit 2 ;;
esac

year="${month%-*}"
number="${month#*-}"
number="${number#0}"
if [ "$number" = 1 ]; then
  before="$((year - 1))-12"
else
  before="$(printf '%s-%02d' "$year" "$((number - 1))")"
fi

mkdir -p "$out"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

for wanted in "$month" "$before"; do
  url="https://download.db-ip.com/free/dbip-country-lite-$wanted.mmdb.gz"
  echo "country table: $url"
  curl -fsSL --retry 4 --retry-connrefused --connect-timeout 20 --max-time 300 -o "$tmp/table.gz" "$url" || continue
  gzip -dc "$tmp/table.gz" > "$tmp/table" || continue
  # It opens as a MaxMind file and knows the country of a well-known address.
  if mmdblookup --file "$tmp/table" --ip 8.8.8.8 country iso_code | grep -Eq '^ *"[A-Z][A-Z]" '; then
    chmod 0644 "$tmp/table"
    mv "$tmp/table" "$out/country.mmdb"
    echo "country table: $wanted, $(wc -c < "$out/country.mmdb" | tr -d ' ') bytes"
    exit 0
  fi
  echo "country table: $wanted does not open as a country table in MaxMind format" >&2
done

if [ "$release" != dev ]; then
  echo "country table: neither $month nor $before could be fetched, and a release needs one" >&2
  exit 1
fi
echo "WARNING: country table: neither $month nor $before could be fetched; this image has none" >&2
