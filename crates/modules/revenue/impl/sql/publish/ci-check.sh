#!/usr/bin/env bash
# CI step "publish on real marts" (plan DT7c D13): after `dbt build` into ${DBT_BUILD_SCHEMA}
# (revenue_b<N>), render the publish SQL for that database, run it, assert what the views return
# and diff the marts' DDL against the committed snapshot the Rust tests use.
#
# Needs: WRAPT_DBT_CH_CONTAINER, WRAPT_DBT_CH_USER, WRAPT_DBT_CH_PASSWORD (as images/dbt/run.sh),
# DBT_BUILD_SCHEMA (default revenue_b0); the revenue ClickHouse schema applied and the seed built.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
SNAPSHOT="$HERE/../../tests/fixtures/marts.sql"
CONTAINER="${WRAPT_DBT_CH_CONTAINER:?WRAPT_DBT_CH_CONTAINER}"
USER_NAME="${WRAPT_DBT_CH_USER:-harness}"
: "${WRAPT_DBT_CH_PASSWORD:?WRAPT_DBT_CH_PASSWORD}"
BUILD="${DBT_BUILD_SCHEMA:-revenue_b0}"
DICT="${REVENUE_DICT_DB:-revenue_dict}"
API="${REVENUE_API_DB:-revenue_api}"
NUMBER="${BUILD##*_b}"
case "$NUMBER" in '' | *[!0-9]*) echo "ci-check: ${BUILD} is not revenue_b<number>" >&2; exit 2 ;; esac

ch() {
  CLICKHOUSE_PASSWORD="$WRAPT_DBT_CH_PASSWORD" docker exec -i -e CLICKHOUSE_PASSWORD "$CONTAINER" \
    clickhouse-client --user "$USER_NAME" "$@"
}
fail() { echo "ci-check: FAIL: $*" >&2; exit 1; }
types() { ch --query "SELECT table, name, type FROM system.columns WHERE database = '$API' AND table IN ('account_revenue_facts', 'account_revenue_summary') ORDER BY table, position" </dev/null; }

# 1. The typed placeholder views, as the migration created them.
before="$(types)"
[ -n "$before" ] || fail "the placeholder views of $API are missing (apply the revenue schema first)"

# 2. A mapped customer, so the summary has a row, and the pointer naming this build.
ch --query "INSERT INTO $DICT.customer_links (source_id, stripe_customer_id, account_ref, company_id, company_key, version) VALUES ('demo', 'cus_DT7bSeed0001', 'acme:ws_ci', '0192c000-0000-7000-8000-0000000000c1', 'C-1', 1)" </dev/null
ch --query "SYSTEM RELOAD DICTIONARY $DICT.customer_links_dict" </dev/null
ch --query "INSERT INTO $API.publication (generation, build, build_db, data_through, published_at)
            SELECT coalesce(max(generation), 0) + 1, $NUMBER, '$BUILD', now64(3), now64(3) FROM $API.publication" </dev/null

# 3. Render and run the publish SQL for this build.
for view in facts summary; do
  "$HERE/render.sh" "$view" "$BUILD" "$NUMBER" "$DICT" "$API" | ch --multiquery || fail "the $view view does not compile on the real marts"
done

# 4. What the views return. The ledger's movement source returns the facts view's rows.
MOVEMENTS="$(sed -e "s/\${build}/$BUILD/g" "$HERE/movements.sql" | grep -v '^--')"
CUSTOMERS="$(sed -e "s/\${build}/$BUILD/g" "$HERE/customers.sql" | grep -v '^--')"
ch --multiquery >/dev/null <<SQL || fail "an assertion on the published views failed"
SELECT throwIf(count() = 0, 'account_revenue_facts is empty') FROM $API.account_revenue_facts;
SELECT throwIf(uniqExact(kind) != 5, 'account_revenue_facts lacks a movement kind') FROM $API.account_revenue_facts;
SELECT throwIf(count() = 0, 'account_revenue_summary is empty') FROM $API.account_revenue_summary;
SELECT throwIf(countIf(account_ref = 'acme:ws_ci' AND company_ref = '0192c000-0000-7000-8000-0000000000c1') = 0, 'the dictionary link does not reach the facts') FROM $API.account_revenue_facts;
SELECT throwIf(countIf(account_ref = 'acme:ws_ci') != 1, 'the summary has no single row for the mapped account') FROM $API.account_revenue_summary;
SELECT throwIf(countIf(billing_interval NOT IN ('month', 'quarter', 'year')) > 0, 'billing_interval out of range') FROM $API.account_revenue_facts;
SELECT throwIf((SELECT count() FROM ($MOVEMENTS)) != (SELECT count() FROM $API.account_revenue_facts), 'the ledger source and the facts view disagree on the number of movements');
SELECT throwIf(countIf(origin = '') > 0, 'a movement without an origin key') FROM ($MOVEMENTS);
SELECT throwIf(count() = 0, 'the customer state query returns nothing') FROM ($CUSTOMERS);
SQL
after="$(types)"
[ "$before" = "$after" ] || { diff <(echo "$before") <(echo "$after") >&2 || true; fail "the published views' columns differ from the placeholder views"; }

# 5. The marts' DDL against the snapshot the Rust tests build their fixtures from.
CLICKHOUSE_PASSWORD="$WRAPT_DBT_CH_PASSWORD" WRAPT_CH_CMD="docker exec -i -e CLICKHOUSE_PASSWORD $CONTAINER clickhouse-client --user $USER_NAME --multiquery" \
  "$HERE/../../tests/fixtures/snapshot-marts.sh" "$BUILD" > "${TMPDIR:-/tmp}/marts.actual.sql"
diff -u "$SNAPSHOT" "${TMPDIR:-/tmp}/marts.actual.sql" >&2 || fail "the marts' DDL differs from tests/fixtures/marts.sql (regenerate it with snapshot-marts.sh)"
echo "ci-check: publish SQL, view types and the mart snapshot are consistent for $BUILD"
