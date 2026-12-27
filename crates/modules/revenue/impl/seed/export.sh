#!/usr/bin/env bash
# Regenerates marts.jsonl, the dev-seed fixture of the revenue marts (DT7c K1).
#
# The development seed (`wrapt-server seed`) publishes these rows as build 1 when no dbt runner
# is configured (`[revenue.runner] kind = "none"`, the default), so the Revenue screens have data
# on a fresh stack without Docker. The rows are what `images/dbt/run.sh` builds from the fictional
# synthetic seed (`crates/modules/revenue/dbt/synthetic/`, source `demo`, 10 customers, base seed
# without scenarios).
#
# FROZEN: the models read now() and today() (inferred churn, mrr_daily up to today), so the file
# is a snapshot of the day it was generated (the seed re-bases it to the seed day when it publishes
# it: `rebase` in src/seed.rs reads it as it stood in 2024-10 and moves that month to the seed month); regenerate it when the dbt models or the synthetic
# seed change (the Rust test `seed_fixture_matches_the_marts_snapshot` fails when the columns
# no longer fit tests/fixtures/marts.sql).
#
# Output: one line per row, `<table>\t<JSONEachRow object>`, tables in marts.sql order.
#
# Usage (a disposable ClickHouse; the lane container or `images/dbt/run.sh up`):
#   export WRAPT_DBT_CH_CONTAINER=... WRAPT_DBT_CH_PASSWORD=... [WRAPT_DBT_IMAGE=...]
#   DBT_BUILD_SCHEMA=revenue_seedgen images/dbt/run.sh schema
#   DBT_BUILD_SCHEMA=revenue_seedgen images/dbt/run.sh seed --reset      # base seed, no scenarios
#   DBT_BUILD_SCHEMA=revenue_seedgen images/dbt/run.sh dbt build --exclude tag:real_data
#   DBT_BUILD_SCHEMA=revenue_seedgen crates/modules/revenue/impl/seed/export.sh
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
CONTAINER="${WRAPT_DBT_CH_CONTAINER:?set WRAPT_DBT_CH_CONTAINER}"
USER_NAME="${WRAPT_DBT_CH_USER:-harness}"
: "${WRAPT_DBT_CH_PASSWORD:?set WRAPT_DBT_CH_PASSWORD}"
SCHEMA="${DBT_BUILD_SCHEMA:-revenue_b0}"
TABLES="$(sed -n 's/^CREATE TABLE \${build}\.\([a-z_0-9]*\)$/\1/p' "$HERE/../tests/fixtures/marts.sql")"
[ -n "$TABLES" ] || { echo "export.sh: no tables in marts.sql" >&2; exit 1; }
OUT="$HERE/marts.jsonl"
: > "$OUT"
for t in $TABLES; do
  CLICKHOUSE_PASSWORD="$WRAPT_DBT_CH_PASSWORD" docker exec -i -e CLICKHOUSE_PASSWORD "$CONTAINER" \
    clickhouse-client --user "$USER_NAME" \
    --query "SELECT * FROM $SCHEMA.$t ORDER BY tuple(*) FORMAT JSONEachRow" \
    | awk -v t="$t" '{ print t "\t" $0 }' >> "$OUT"
done
echo "wrote $OUT ($(wc -l < "$OUT" | tr -d ' ') rows, $(wc -c < "$OUT" | tr -d ' ') bytes)"
cut -f1 "$OUT" | sort | uniq -c
