#!/usr/bin/env bash
# Repository guard for the revenue dbt project (plan DT7b D3, layer 2; ADR-0073).
# Real customer identifiers must never enter the repository. This scans files for:
#   (a) Stripe-style ids: <prefix>_ + 8 or more alphanumerics with a digit or an upper-case
#       letter, except ids that contain DT7bSeed, DT7cSeed or DT7cFix (the fictional seed infixes);
#   (b) e-mail addresses whose domain does not end in .example;
#   (c) domain names with a common real top-level domain, except the reviewed allowlist below.
#   (d) UUID-shaped literals (8-4-4-4-12 hex), which may be real tenant or user ids.
# Findings print as file:line: (rule) and the first 4 characters of the value, never the value.
# Usage: scan-identifiers.sh [path...]   (default: the dbt project)
# Exit 1 on any finding. Works with bash 3.2 (macOS) and GNU tools.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
if [ $# -eq 0 ]; then
  set -- "$ROOT/crates/modules/revenue/dbt"
fi

# Reviewed allowlist: vendor documentation domains only. Add a domain here only after review.
ALLOW_DOMAINS='stripe.com docs.stripe.com dashboard.stripe.com chartmogul.com help.chartmogul.com clickhouse.com getdbt.com docs.getdbt.com github.com'

PREFIXES='cus|sub|in|ii|il|si|price|prod|ch|re|txn|cn|pi|py|po|evt|acct'
ID_RE="\\b(${PREFIXES})_[A-Za-z0-9]{8,}\\b"
EMAIL_RE='[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}'
TLDS='com|io|net|org|co|ai|dev|app|me|us|uk|de|fr|ru|eu|info|biz|tech|cloud|xyz|ly|tv|ca|au|jp|tr'
UUID_RE='\b[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}\b'
DOMAIN_RE="\\b[A-Za-z0-9-]+(\\.[A-Za-z0-9-]+)*\\.(${TLDS})\\b"

fail=0

# report <file> <rule> : reads "line:value" pairs on stdin, prints masked findings
report() {
  local file="$1" rule="$2" line value
  while IFS=: read -r line value; do
    [ -n "$line" ] || continue
    printf '%s:%s: (%s) %s…\n' "$file" "$line" "$rule" "$(printf '%s' "$value" | cut -c1-4)"
  done
}

allowed() { # is $1 (lower-case) an allowlisted domain?
  local d
  for d in $ALLOW_DOMAINS; do [ "$d" = "$1" ] && return 0; done
  return 1
}

scan_file() {
  local f="$1"
  # (a) ids: needs a digit or an upper-case letter after the underscore; skip the DT7bSeed, DT7cSeed and DT7cFix infixes
  grep -noE "$ID_RE" "$f" 2>/dev/null \
    | grep -E ':[a-z]+_[A-Za-z0-9]*[A-Z0-9]' | grep -vE 'DT7[bc](Seed|Fix)' | report "$f" a || true
  # (b) e-mail addresses outside .example
  grep -noE "$EMAIL_RE" "$f" 2>/dev/null | grep -vE '\.example$' | report "$f" b || true
  # (d) UUID-shaped literals
  grep -noE "$UUID_RE" "$f" 2>/dev/null | report "$f" d || true
  # (c) real-TLD domains outside the allowlist (an e-mail address is reported by (b) only)
  local hits line dom
  hits="$(grep -noE "$DOMAIN_RE" "$f" 2>/dev/null || true)"
  if [ -n "$hits" ]; then
    while IFS=: read -r line dom; do
      [ -n "$line" ] || continue
      local lc
      lc="$(printf '%s' "$dom" | tr 'A-Z' 'a-z')"
      allowed "$lc" && continue
      # skip the domain part of an e-mail address on that line, which (b) already judged
      if sed -n "${line}p" "$f" | grep -oE "$EMAIL_RE" | grep -qiF "@$dom"; then continue; fi
      printf '%s:%s: (c) %s…\n' "$f" "$line" "$(printf '%s' "$dom" | cut -c1-4)"
    done <<EOF2
$hits
EOF2
  fi
}

while IFS= read -r f; do
  out="$(scan_file "$f")"
  if [ -n "$out" ]; then printf '%s\n' "$out"; fail=1; fi
done < <(find "$@" -type f ! -path '*/target/*' ! -path '*/dbt_packages/*' ! -path '*/logs/*' ! -path '*/.git/*' | sort)

if [ "$fail" = 0 ]; then echo "scan-identifiers: clean"; else echo "scan-identifiers: FINDINGS (values masked)" >&2; fi
exit "$fail"
