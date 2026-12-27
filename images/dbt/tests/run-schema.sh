#!/usr/bin/env bash
# Test for `run.sh schema` (plan DT7b T5). Needs a DISPOSABLE ClickHouse that WRAPT_DBT_CH_CONTAINER
# names (running) and WRAPT_DBT_CH_PASSWORD. It DROPS revenue_raw and revenue_dict first.
# Asserts: after `run.sh schema` there are 12 raw tables (DT7b's 11 plus DT7c's checkout sessions),
# 5 dict tables and 3 dictionaries (DT7c adds exclusions, subscription_mrr_overrides and
# customer_links with its dictionary); a second run succeeds and changes nothing.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
RUN="$HERE/../run.sh"
CONTAINER="${WRAPT_DBT_CH_CONTAINER:?set WRAPT_DBT_CH_CONTAINER}"
USER_="${WRAPT_DBT_CH_USER:-harness}"
: "${WRAPT_DBT_CH_PASSWORD:?set WRAPT_DBT_CH_PASSWORD}"
failures=0
pass() { echo "ok $1"; }
fail() { echo "FAIL $1"; failures=$((failures + 1)); }
q() { CLICKHOUSE_PASSWORD="$WRAPT_DBT_CH_PASSWORD" docker exec -e CLICKHOUSE_PASSWORD "$CONTAINER" clickhouse-client --user "$USER_" -q "$1"; }
snapshot() { q "SELECT database, name, engine, create_table_query FROM system.tables WHERE database IN ('revenue_raw','revenue_dict') ORDER BY database, name" | md5sum | cut -d' ' -f1; }

q "DROP DATABASE IF EXISTS revenue_raw SYNC"
q "DROP DATABASE IF EXISTS revenue_dict SYNC"

if "$RUN" schema >/dev/null 2>&1; then pass first-run; else fail first-run; fi
raw="$(q "SELECT count() FROM system.tables WHERE database = 'revenue_raw' AND name LIKE 'stripe\\_%'")"
dict_tables="$(q "SELECT count() FROM system.tables WHERE database = 'revenue_dict' AND engine = 'ReplacingMergeTree'")"
dicts="$(q "SELECT count() FROM system.dictionaries WHERE database = 'revenue_dict'")"
[ "$raw" = 12 ] && pass raw-tables-12 || fail "raw-tables-12 (got $raw)"
[ "$dict_tables" = 6 ] && pass dict-tables-6 || fail "dict-tables-6 (got $dict_tables)"
[ "$dicts" = 4 ] && pass dictionaries-4 || fail "dictionaries-4 (got $dicts)"
before="$(snapshot)"
if "$RUN" schema >/dev/null 2>&1; then pass second-run; else fail second-run; fi
[ "$(snapshot)" = "$before" ] && pass idempotent || fail idempotent

[ "$failures" = 0 ] || { echo "$failures failure(s)"; exit 1; }
echo "all passed"
