#!/usr/bin/env bash
# CI step "read SQL on real marts" (plan DT7c D13, D17): after `dbt build` into ${DBT_BUILD_SCHEMA}
# (revenue_b<N>), render every query of this directory the way the Rust read service does (the
# `${plan}` fragment, the backticked build database, the cohort table) and run it with sample
# ClickHouse query parameters against the real marts. A column the marts do not have, a type that
# does not fit or a query that no longer parses fails the pull request; the headline queries must
# return rows on the seed.
#
# Needs: WRAPT_DBT_CH_CONTAINER, WRAPT_DBT_CH_USER, WRAPT_DBT_CH_PASSWORD (as images/dbt/run.sh),
# DBT_BUILD_SCHEMA (default revenue_b0); the seed built.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
CONTAINER="${WRAPT_DBT_CH_CONTAINER:?WRAPT_DBT_CH_CONTAINER}"
USER_NAME="${WRAPT_DBT_CH_USER:-harness}"
: "${WRAPT_DBT_CH_PASSWORD:?WRAPT_DBT_CH_PASSWORD}"
BUILD="${DBT_BUILD_SCHEMA:-revenue_b0}"
case "$BUILD" in *[!A-Za-z0-9_]* | '') echo "read ci-check: bad build database name" >&2; exit 2 ;; esac

ch() {
  CLICKHOUSE_PASSWORD="$WRAPT_DBT_CH_PASSWORD" docker exec -i -e CLICKHOUSE_PASSWORD "$CONTAINER" \
    clickhouse-client --user "$USER_NAME" "$@"
}
fail() { echo "read ci-check: FAIL: $*" >&2; exit 1; }

strip() { grep -v '^[[:space:]]*--' "$1"; }
PLAN="$(strip "$HERE/_plan.sql")"
# render <file> [cohort_table]
render() {
  local text
  text="$(strip "$HERE/$1")"
  text="${text//'${plan}'/$PLAN}"
  text="${text//'${build}'/\`$BUILD\`}"
  if [ -n "${2:-}" ]; then text="${text//'${cohort_table}'/$2}"; fi
  printf '%s\n' "$text"
}

# A real customer of the seed for the per-customer queries.
read -r SRC CUS < <(ch --query "SELECT source_id, customer_id FROM \`$BUILD\`.customer_snapshot ORDER BY current_mrr DESC, customer_id LIMIT 1 FORMAT TSV" </dev/null)
[ -n "${SRC:-}" ] || fail "the seed has no customers"

COMMON=(--param_tz=Europe/London --param_source=all --param_from=2000-01-01 --param_to=2099-12-31 --param_granularity=month)
# run <file> <min rows> [cohort table] -- <extra client args>
run() {
  local file="$1" min="$2" table="" rows
  shift 2
  if [ "${1:-}" != "--" ]; then table="$1"; shift; fi
  shift
  rows="$(render "$file" "$table" | ch "$@" --format TSV 2>&1)" || fail "$file does not run on the real marts: $rows"
  local count
  count="$(printf '%s' "$rows" | grep -c . || true)"
  [ "$count" -ge "$min" ] || fail "$file returned $count row(s), expected at least $min"
  echo "read ci-check: $file ok ($count row(s))"
}

run summary_tiles.sql 1 -- "${COMMON[@]}"
run mrr_series.sql 1 -- "${COMMON[@]}"
run movement_series.sql 1 -- "${COMMON[@]}"
run churn_series.sql 1 -- "${COMMON[@]}"
for kind in new churn reactivation; do
  run movements.sql 1 -- "${COMMON[@]}" --param_kind=$kind --param_customer= --param_use_customers=0 --param_customers='[]' --param_order=largest --param_limit=50
done
run movements.sql 1 -- --param_tz=Europe/London --param_from=2000-01-01 --param_to=2099-12-31 --param_kind= --param_customer="$CUS" \
  --param_use_customers=1 --param_customers="['$SRC/$CUS']" \
  --param_source="$SRC" --param_order=newest --param_limit=50
for table in cohort_matrix cohort_matrix_weekly cohort_matrix_quarterly cohort_matrix_yearly; do
  run cohorts.sql 0 "$table" -- --param_source=all
done
run customers.sql 1 -- --param_source=all --param_q= --param_plan= --param_interval= --param_status=all \
  --param_mrr_min=0 --param_mrr_max=-1 --param_seats_min=0 --param_seats_max=-1 --param_cohort= \
  --param_mapped=-1 --param_linked='[]' --param_has_after=0 --param_after_mrr=0 --param_after_source= \
  --param_after_customer= --param_limit=51
run customers.sql 0 -- --param_source=all --param_q=a --param_plan=Team --param_interval=month --param_status=active \
  --param_mrr_min=1 --param_mrr_max=100000000 --param_seats_min=0 --param_seats_max=100000 --param_cohort=2020-01-01 \
  --param_mapped=0 --param_linked="['$SRC/$CUS']" --param_has_after=1 --param_after_mrr=100000000 \
  --param_after_source=a --param_after_customer=b --param_limit=51
run seats_summary.sql 1 -- --param_source=all
for file in customer_head.sql customer_mrr_history.sql customer_subscriptions.sql customer_invoices.sql customer_payments.sql; do
  run "$file" 0 -- --param_source="$SRC" --param_customer="$CUS"
done
run customer_head.sql 1 -- --param_source="$SRC" --param_customer="$CUS"
run cashflow_windows.sql 1 -- --param_source=all --param_as_of=2099-12-31
run cashflow_daily.sql 0 -- "${COMMON[@]}"
run prepayments.sql 0 -- "${COMMON[@]}"
run metered.sql 0 -- "${COMMON[@]}"

# Every query file of this directory is covered above (a new file without a line here fails).
for f in "$HERE"/*.sql; do
  b="$(basename "$f")"
  [ "$b" = _plan.sql ] && continue
  grep -q "$b" "${BASH_SOURCE[0]}" || fail "$b is not run by this script"
done
echo "read ci-check: every read query runs on the real marts for $BUILD"
