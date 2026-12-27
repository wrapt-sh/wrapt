#!/usr/bin/env bash
# Test for images/dbt/scan-identifiers.sh. Dirty fixtures are built at run time by string
# concatenation, so no id-shaped literal appears in the repository.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
SCAN="$HERE/../scan-identifiers.sh"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
failures=0

expect() { # name, expected exit, output pattern ('' for none), then the scan arguments
  local name="$1" want="$2" pat="$3"; shift 3
  local out rc=0
  out="$("$SCAN" "$@" 2>&1)" || rc=$?
  if [ "$rc" != "$want" ]; then echo "FAIL $name: exit $rc, wanted $want"; failures=$((failures + 1)); return; fi
  if [ -n "$pat" ] && ! printf '%s\n' "$out" | grep -Eq "$pat"; then
    echo "FAIL $name: output lacks /$pat/"; failures=$((failures + 1)); return
  fi
  echo "ok   $name"
}

mkdir -p "$TMP/clean" "$TMP/a" "$TMP/b" "$TMP/c" "$TMP/d" "$TMP/mask"
printf '%s\n' "-- fixture $(printf '%s_%s' cus DT7bSeed0001) for billing@acme.example, see https://docs.stripe.com/billing" > "$TMP/clean/ok.sql"
printf '%s\n' "select 1 -- no ids here" >> "$TMP/clean/ok.sql"

printf '%s\n' "-- $(printf '%s_%s' cus Zz9Fake0001)" > "$TMP/a/id.sql"
printf '%s\n' "-- $(printf '%s_%s' sub Zz9Fake0002) and $(printf '%s_%s' in 1Zz9Fake0003)" > "$TMP/a/ids2.sql"
printf '%s\n' "-- contact $(printf '%s@%s.%s' jane.doe fake-corp com)" > "$TMP/b/mail.md"
printf '%s\n' "-- see $(printf '%s.%s.%s' www fake-corp io)" > "$TMP/c/domain.md"
printf '%s\n' "$(printf '%s_%s' cus Zz9Fake0004)" > "$TMP/mask/m.sql"
printf '%s\n' "-- tenant $(printf '%s-%s-%s-%s-%s' 0190a1b2 c3d4 7e5f 8a9b 0c1d2e3f4a5b)" > "$TMP/d/uuid.sql"
printf '%s\n' "-- not a uuid: $(printf '%s-%s-%s' 0190a1b2 c3d4 7e5f) and 12345678-1234" >> "$TMP/clean/ok.sql"

expect clean-passes 0 'clean' "$TMP/clean"
expect rule-a-fires 1 'id\.sql:1: \(a\) cus_' "$TMP/a"
expect rule-a-second-file 1 'ids2.sql' "$TMP/a"
expect rule-b-fires 1 '\(b\)' "$TMP/b"
expect rule-c-fires 1 '\(c\)' "$TMP/c"
expect rule-d-fires 1 'uuid\.sql:1: \(d\) 0190' "$TMP/d"
out="$("$SCAN" "$TMP/d" 2>&1 || true)"
if printf '%s' "$out" | grep -q '0c1d2e3f4a5b'; then echo "FAIL mask-uuid: value leaked"; failures=$((failures + 1)); else echo "ok   mask-uuid"; fi
# values are masked: only the first 4 characters then an ellipsis
out="$("$SCAN" "$TMP/mask" 2>&1 || true)"
if printf '%s' "$out" | grep -q 'Zz9Fake0004'; then echo "FAIL mask: value leaked"; failures=$((failures + 1)); else echo "ok   mask-hides-value"; fi
printf '%s' "$out" | grep -q 'cus_…' && echo "ok   mask-shows-prefix" || { echo "FAIL mask-shows-prefix"; failures=$((failures + 1)); }

[ "$failures" = 0 ] || { echo "$failures failure(s)"; exit 1; }
echo "all passed"
