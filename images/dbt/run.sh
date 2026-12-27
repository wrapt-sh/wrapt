#!/usr/bin/env bash
# Local command for the revenue dbt build (plan DT7b D9, ADR-0073).
#
# Usage: images/dbt/run.sh <command> [args...]
#   up        start a disposable ClickHouse container (unless it already runs) and wait for it
#   down      remove that container and its volume
#   image     build the wrapt-dbt image (images/dbt/build.sh)
#   dbt ARGS  run any dbt command in the image against that container
#   schema    create the revenue ClickHouse objects (every migration of wrapt-revenue-clickhouse,
#             placeholders replaced by revenue_raw / revenue_dict / revenue_api); idempotent.
#             Provisions DISPOSABLE servers only (the lane container, CI's service, a throwaway local
#             container). The shared stack gets this schema from `wrapt-server migrate` once DT7c
#             registers it. Never point this at the owner's shared ClickHouse.
#   seed      load crates/modules/revenue/dbt/synthetic/ (fictional source "demo") into revenue_raw and
#             revenue_dict, then reload both dictionaries. Refuses when source "demo" already has rows,
#             unless --reset (truncates the raw and dict tables first). --scenarios also loads
#             synthetic/scenarios/ (tombstones, a late-fetched customer, a second source "demo2",
#             exclusion rows and MRR overrides; DT7c); without it the seed is DT7b's, which the
#             equality check needs
#   check [F] run synthetic/F (default checks.sql) against ${DBT_BUILD_SCHEMA}; non-zero exit when a
#             check fails. checks.sql holds the base facts, scenario-checks.sql the DT7c scenarios
#             (needs seed --scenarios), cutoff-checks.sql the frozen-input facts (see `cutoff`)
#   cutoff    build into ${DBT_BUILD_SCHEMA}_cut with raw_cutoff 2026-01-01 (the scenarios fetch one
#             customer later) and run cutoff-checks.sql against it
#   equality  prove the DT7c edits change nothing without scenario rows: seed --reset (base seed only),
#             build the DT7b project (git commit ${WRAPT_DBT_REF:-9436e8f6}) into ${DBT_BUILD_SCHEMA}_ref
#             and this project into ${DBT_BUILD_SCHEMA}_eq, compare row count and a row hash per table
#             (subscription_mrr_events without its new origin column, which must be empty); then
#             runs checks.sql against the base seed build (${DBT_BUILD_SCHEMA}_eq)
#   all       up (only if the container is not running), image, schema, seed --reset --scenarios,
#             dbt build --exclude tag:real_data, check scenario-checks.sql, cutoff, equality (which
#             also runs checks.sql on the base seed build). Tests tagged
#             real_data assert figures only real data can meet (ADR-0073 section 7) and are left out of
#             synthetic builds; the staging and production nightly builds run them
#
# Settings (environment):
#   WRAPT_DBT_CH_CONTAINER  ClickHouse container name or id (default wrapt-revenue-dbt-ch);
#                             `up`, `down` and `all` create or remove it and refuse a name that does
#                             not start with "wrapt-"; the other commands only use it (CI passes
#                             its service container's id)
#   WRAPT_DBT_CH_PORT       host port for `up` on 127.0.0.1 (default 18123)
#   WRAPT_DBT_CH_USER       ClickHouse user (default wrapt)
#   WRAPT_DBT_CH_PASSWORD   ClickHouse password (required, never printed)
#   DBT_BUILD_SCHEMA          target database (default revenue_b0)
#   DBT_REPORTING_TIMEZONE    session timezone for month boundaries (default Europe/London)
#   WRAPT_DBT_IMAGE         image tag (default wrapt-dbt:<12-char git sha>)
#   WRAPT_DBT_OUT           host directory for dbt's target/ and logs/ (default <repo>/target/dbt)
# The password reaches clickhouse-client through the CLICKHOUSE_PASSWORD environment variable
# (docker exec -e), never through an argument list.
# The ClickHouse container is disposable: this is not for the owner's shared stack.
# Works with bash 3.2 (macOS) and Ubuntu.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
CH_IMAGE="clickhouse/clickhouse-server:26.8.36.3-alpine"
CONTAINER="${WRAPT_DBT_CH_CONTAINER:-wrapt-revenue-dbt-ch}"
PORT="${WRAPT_DBT_CH_PORT:-18123}"
CH_USER="${WRAPT_DBT_CH_USER:-harness}"
SCHEMA="${DBT_BUILD_SCHEMA:-revenue_b0}"
TZ_NAME="${DBT_REPORTING_TIMEZONE:-Europe/London}"
OUT="${WRAPT_DBT_OUT:-$ROOT/target/dbt}"

usage() { sed -n '2,/^set -euo/p' "$0" | sed '$d' | sed 's/^# \{0,1\}//'; }
die() { echo "run.sh: $*" >&2; exit 1; }

image_tag() { echo "${WRAPT_DBT_IMAGE:-wrapt-dbt:$(git -C "$ROOT" rev-parse --short=12 HEAD)}"; }
need_password() { [ -n "${WRAPT_DBT_CH_PASSWORD:-}" ] || die "WRAPT_DBT_CH_PASSWORD is required"; }
# On a GitHub Actions runner the ClickHouse service container is addressed by its id, which cannot
# start with 'wrapt-'; the runner's containers are disposable.
need_name() { [ "${GITHUB_ACTIONS:-}" = true ] && return 0; case "$CONTAINER" in wrapt-*) ;; *) die "refusing container name '$CONTAINER': it must start with 'wrapt-'" ;; esac; }

cmd_up() {
  need_name; need_password
  if [ "$(docker inspect -f '{{.State.Running}}' "$CONTAINER" 2>/dev/null || true)" = true ]; then
    echo "$CONTAINER is already running"
  else
    docker rm -f -v "$CONTAINER" >/dev/null 2>&1 || true
    # The password reaches docker through the environment, not the argument list.
    CLICKHOUSE_PASSWORD="$WRAPT_DBT_CH_PASSWORD" docker run -d --name "$CONTAINER" \
      -p "127.0.0.1:$PORT:8123" \
      -e "CLICKHOUSE_USER=$CH_USER" -e CLICKHOUSE_PASSWORD \
      -e CLICKHOUSE_DEFAULT_ACCESS_MANAGEMENT=1 \
      --ulimit nofile=262144:262144 \
      "$CH_IMAGE" >/dev/null
  fi
  local i
  for i in $(seq 1 60); do
    if curl -fsS "http://127.0.0.1:$PORT/ping" >/dev/null 2>&1; then echo "ClickHouse is up on 127.0.0.1:$PORT"; return 0; fi
    sleep 1
  done
  die "ClickHouse did not answer /ping within 60 s"
}

cmd_down() {
  need_name
  docker rm -f -v "$CONTAINER" >/dev/null 2>&1 || true
  echo "removed $CONTAINER"
}

cmd_dbt() {
  need_password
  mkdir -p "$OUT"
  # The container user is uid 10001; the output directory must be writable by it.
  chmod 777 "$OUT"
  DBT_CLICKHOUSE_PASSWORD="$WRAPT_DBT_CH_PASSWORD" docker run --rm \
    --network "container:$CONTAINER" \
    -e DBT_CLICKHOUSE_HOST=127.0.0.1 -e DBT_CLICKHOUSE_PORT=8123 \
    -e "DBT_CLICKHOUSE_USER=$CH_USER" -e DBT_CLICKHOUSE_PASSWORD \
    -e "DBT_BUILD_SCHEMA=$SCHEMA" -e "DBT_REPORTING_TIMEZONE=$TZ_NAME" \
    -v "$OUT:/tmp/dbt" \
    "$(image_tag)" "$@"
}

MIGRATIONS="$ROOT/crates/modules/revenue/clickhouse/migrations"
SYNTH="$ROOT/crates/modules/revenue/dbt/synthetic"
RAW_DB=revenue_raw
DICT_DB=revenue_dict
API_DB=revenue_api
SOURCE_ID=demo
RAW_TABLES="stripe_customers stripe_products stripe_prices stripe_subscriptions stripe_subscription_items stripe_invoices stripe_invoice_lines stripe_charges stripe_refunds stripe_balance_transactions stripe_credit_notes"
DICT_TABLES="seat_settings price_overrides exclusions subscription_mrr_overrides"

# ch [clickhouse-client args...]: run clickhouse-client in the container; SQL on stdin or --query.
ch() {
  need_password
  CLICKHOUSE_PASSWORD="$WRAPT_DBT_CH_PASSWORD" docker exec -i -e CLICKHOUSE_PASSWORD "$CONTAINER" \
    clickhouse-client --user "$CH_USER" "$@"
}
subst() { sed -e "s/\${revenue_raw}/$RAW_DB/g" -e "s/\${revenue_dict}/$DICT_DB/g" -e "s/\${revenue_api}/$API_DB/g"; }

cmd_schema() {
  local f n=0
  for f in "$MIGRATIONS"/*.sql; do
    [ -e "$f" ] || die "no migrations in $MIGRATIONS"
    subst < "$f" | ch --multiquery
    n=$((n + 1))
  done
  echo "schema: applied $n migrations to $CONTAINER"
}

seed_rows() { # rows for source "demo" across the raw and dict tables
  local t total=0 c
  for t in $RAW_TABLES; do
    c="$(ch --query "SELECT count() FROM $RAW_DB.$t WHERE source_id = '$SOURCE_ID'")"; total=$((total + c))
  done
  for t in $DICT_TABLES; do
    c="$(ch --query "SELECT count() FROM $DICT_DB.$t WHERE source_id = '$SOURCE_ID'")"; total=$((total + c))
  done
  echo "$total"
}

cmd_seed() {
  local reset=0 scenarios=0 a
  for a in "$@"; do
    case "$a" in --reset) reset=1 ;; --scenarios) scenarios=1 ;; *) die "seed: unknown argument '$a'" ;; esac
  done
  [ -d "$SYNTH" ] || die "no synthetic seed at $SYNTH"
  local t existing
  existing="$(seed_rows)" || die "seed: the schema is missing; run 'run.sh schema' first"
  if [ "$existing" != 0 ]; then
    [ "$reset" = 1 ] || die "seed: source '$SOURCE_ID' already has $existing rows; use --reset to replace them"
    for t in $RAW_TABLES; do ch --query "TRUNCATE TABLE $RAW_DB.$t"; done
    for t in $DICT_TABLES; do ch --query "TRUNCATE TABLE $DICT_DB.$t"; done
  fi
  local dir dirs="$SYNTH"
  [ "$scenarios" = 1 ] && dirs="$SYNTH $SYNTH/scenarios"
  for dir in $dirs; do
    for t in $RAW_TABLES; do
      [ -s "$dir/stripe/$t.ndjson" ] || continue
      [ -f "$SYNTH/load/$t.sql" ] || die "seed: missing load/$t.sql"
      ch --query "$(subst < "$SYNTH/load/$t.sql")" < "$dir/stripe/$t.ndjson"
    done
    for t in $DICT_TABLES; do
      [ -s "$dir/dict/$t.ndjson" ] || continue
      ch --query "INSERT INTO $DICT_DB.$t FORMAT JSONEachRow" < "$dir/dict/$t.ndjson"
    done
  done
  ch --query "SYSTEM RELOAD DICTIONARY $DICT_DB.seat_settings_dict"
  ch --query "SYSTEM RELOAD DICTIONARY $DICT_DB.price_overrides_dict"
  echo "seed: loaded source '$SOURCE_ID' ($(seed_rows) rows)"
}

cmd_check() {
  local sql="$SYNTH/${1:-checks.sql}" stmt out failed=0 total=0
  [ -f "$sql" ] || die "no checks at $sql"
  # One statement per check (each ends with ';' at the end of a line). The comment lines are kept.
  while IFS= read -r -d $'\001' stmt; do
    case "$stmt" in *throwIf*) ;; *) continue ;; esac
    total=$((total + 1))
    if out="$(printf '%s' "$stmt" | sed "s/\${build}/$SCHEMA/g" | ch --session_timezone "$TZ_NAME" 2>&1)"; then :; else
      failed=$((failed + 1))
      echo "FAIL: $(printf '%s\n' "$out" | grep -m1 'DB::Exception' | sed -E 's/.*DB::Exception: //; s/: (W|w)hile executing.*//; s/ \(FUNCTION_THROW_IF_VALUE_IS_NON_ZERO\).*//' | cut -c1-240)"
    fi
  done < <(awk 'BEGIN{ORS=""} {print $0 "\n"} /;[[:space:]]*$/ {printf "\001"}' "$sql")
  [ "$total" -gt 0 ] || die "check: no checks found in checks.sql"
  echo "check: $((total - failed)) of $total passed on schema $SCHEMA"
  [ "$failed" = 0 ]
}

container_running() { [ "$(docker inspect -f '{{.State.Running}}' "$CONTAINER" 2>/dev/null || true)" = true ]; }

cmd_all() {
  need_name
  container_running || cmd_up
  "$ROOT/images/dbt/build.sh" >/dev/null
  cmd_schema
  cmd_seed --reset --scenarios
  cmd_dbt build --exclude tag:real_data
  cmd_check scenario-checks.sql
  cmd_cutoff
  cmd_equality
}

# The schema name for builds besides the main one.
BASE_SCHEMA="$SCHEMA"
variant() { echo "${BASE_SCHEMA}_$1"; }

cmd_cutoff() {
  local main="$SCHEMA"
  SCHEMA="$(variant cut)"
  cmd_dbt build --exclude tag:real_data --vars '{raw_cutoff: "2026-01-01 00:00:00"}'
  cmd_check cutoff-checks.sql
  SCHEMA="$main"
}

# Rows and a row hash per table of a schema (views excluded). subscription_mrr_events is hashed
# without its origin column (added by DT7c, empty without overrides).
# mrr_daily gets one row per day up to today(), so a run that crosses midnight would hash a
# different row count on each side. It is therefore hashed only for dates before $2 (the day
# before the date captured when the equality run started, which also covers the offset between
# UTC and the reporting timezone); every earlier day is final and identical on both sides.
# The same holds for every table that spans periods up to the current one: the cohort matrices
# (cohort_month plus period_offset is the snapshot period) and customer_mrr_monthly end at the
# current week, month, quarter or year, so a run that crosses that boundary (a Sunday night
# run, 2026-11-29, hashed cohort_matrix_weekly with 989 rows against 996) holds one more period
# on the side built later. They are hashed only for snapshot periods that start before the
# period containing $2, which are closed on both sides.
table_hashes() {
  local schema="$1" asof="$2" t cols where=""
  for t in $(ch --query "SELECT name FROM system.tables WHERE database = '$schema' AND engine NOT LIKE '%View%' ORDER BY name"); do
    cols="*" where=""
    [ "$t" = subscription_mrr_events ] && cols="* EXCEPT origin"
    # total_quantity was 0 in the baseline and is the paid seats now (A2-4); the seats are
    # checked by tests/mrr_daily_seats_not_zero.sql.
    [ "$t" = mrr_daily ] && cols="* EXCEPT total_quantity" && where="WHERE date < toDate('$asof')"
    case "$t" in
      cohort_matrix) where="WHERE addMonths(cohort_month, period_offset) < toStartOfMonth(toDate('$asof'))" ;;
      cohort_matrix_weekly) where="WHERE addWeeks(cohort_month, period_offset) < toMonday(toDate('$asof'))" ;;
      cohort_matrix_quarterly) where="WHERE addQuarters(cohort_month, period_offset) < toStartOfQuarter(toDate('$asof'))" ;;
      cohort_matrix_yearly) where="WHERE addYears(cohort_month, period_offset) < toStartOfYear(toDate('$asof'))" ;;
      customer_mrr_monthly) where="WHERE snapshot_month < toStartOfMonth(toDate('$asof'))" ;;
    esac
    printf '%s\t%s\n' "$t" "$(ch --session_timezone "$TZ_NAME" --query "SELECT count(), sum(cityHash64(toString(tuple($cols)))) FROM $schema.$t $where")"
  done
}

cmd_equality() {
  need_name
  local ref="${WRAPT_DBT_REF:-9436e8f6}" tmp main="$SCHEMA" a b asof
  # Captured once, before either build starts: the open days are left out of mrr_daily's hash.
  asof="$(ch --query "SELECT toString(addDays(toDate(now(), 'UTC'), -1))")"
  tmp="$(mktemp -d)"
  git -C "$ROOT" archive "$ref" crates/modules/revenue/dbt images/dbt | tar -x -C "$tmp"
  # DT7b's project is baked into its own image; its raw reads still go to revenue_raw.
  docker build -q -f "$tmp/images/dbt/Dockerfile" --build-arg "GIT_SHA=$ref" -t "wrapt-dbt:ref-$ref" "$tmp" >/dev/null
  rm -rf "$tmp"
  cmd_seed --reset
  SCHEMA="$(variant ref)"; WRAPT_DBT_IMAGE="wrapt-dbt:ref-$ref" cmd_dbt build --exclude tag:real_data
  SCHEMA="$(variant eq)"; cmd_dbt build --exclude tag:real_data
  SCHEMA="$main"
  a="$(table_hashes "$(variant ref)" "$asof")"; b="$(table_hashes "$(variant eq)" "$asof")"
  [ "$(ch --query "SELECT count() FROM $(variant eq).subscription_mrr_events WHERE origin != ''")" = 0 ] || die "equality: origin is not empty without overrides"
  if [ "$a" = "$b" ]; then
    echo "equality: $(printf '%s\n' "$a" | wc -l | tr -d ' ') tables identical to DT7b ($ref)"
  else
    diff <(printf '%s\n' "$a") <(printf '%s\n' "$b") || true
    die "equality: the tables above differ from DT7b ($ref)"
  fi
  SCHEMA="$(variant eq)"; cmd_check; SCHEMA="$main"
}

[ $# -ge 1 ] || { usage; exit 2; }
sub="$1"; shift
case "$sub" in
  up) cmd_up ;;
  down) cmd_down ;;
  image) "$ROOT/images/dbt/build.sh" ;;
  dbt) cmd_dbt "$@" ;;
  schema) cmd_schema ;;
  seed) cmd_seed "$@" ;;
  check) cmd_check "$@" ;;
  cutoff) cmd_cutoff ;;
  equality) cmd_equality ;;
  all) cmd_all ;;
  -h|--help|help) usage ;;
  *) usage; die "unknown command '$sub'" ;;
esac
