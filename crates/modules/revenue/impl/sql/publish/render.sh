#!/usr/bin/env bash
# Renders the publish SQL for ONE build database, for CI and local proofs (plan DT7c D13, "CI on
# real marts"). The Rust publisher renders the same files with one branch per published or
# publishing build; this script is the one-branch case.
#
# Usage: render.sh <facts|summary> <build_db> <build_number> <revenue_dict_db> <revenue_api_db>
set -euo pipefail
DIR="$(cd "$(dirname "$0")" && pwd)"
view="${1:?view}"; build="${2:?build db}"; number="${3:?build number}"; dict="${4:?dict db}"; api="${5:?api db}"
case "$view" in facts | summary) ;; *) echo "render.sh: view must be facts or summary" >&2; exit 2 ;; esac
sub() { sed -e "s/\${build_number}/$number/g" -e "s/\${build}/$build/g" -e "s/\${revenue_dict}/$dict/g" -e "s/\${revenue_api}/$api/g"; }
branch="$(sub < "$DIR/${view}_branch.sql" | grep -v '^--')"
{
  sub < "$DIR/$view.sql" | grep -v '^--' | grep -v '^\${build_branches}$'
  printf '%s\n' "$branch"
}
