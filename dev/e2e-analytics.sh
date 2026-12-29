#!/usr/bin/env bash
# The setups of Web and Product analytics on a server that has the analytics parts (ADR-0133), from
# the first question to the first visit and the first event, and a contact that only Web analytics
# knows. `dev/e2e.sh` calls this before it
# exports any setting of the main run, whose server has no analytics on purpose.
#
# An isolated topology, every setting explicit:
#   server  127.0.0.1:18083 with the worker, public origin http://localhost:15175, its own database
#           `<main database>_analytics` (created, migrated, seeded, dropped at the end),
#           the collector with a small country table, files in a temporary folder (port 18084)
#   Vite    localhost:15175, proxying /auth and /api to the server
# Then `playwright test -c playwright.analytics.config.ts`, which gets the address of the database
# too: a journey asks for a scheduled job now instead of waiting for its hour. Stops exactly the processes it started
# and drops the database, also on failure. Exits with Playwright's status.
#
# Needs: WRAPT__DB__URL (the main scratch database), psql, curl, node, pnpm, the server binary
# (WRAPT_SERVER_BIN, else target/debug/wrapt-server), and a ClickHouse for tests:
#   WRAPT_TEST_CLICKHOUSE_URL, WRAPT_TEST_CLICKHOUSE_USER, WRAPT_TEST_CLICKHOUSE_PASSWORD
# Without its address the journeys are skipped with a message, except under CI, where that fails.
# The names of the ClickHouse databases are fixed (`analytics`, ...), and they stay: never name one
# whose data matters.
set -euo pipefail

# shellcheck source=lib/legacy-env.sh
. "${BASH_SOURCE[0]%/*}/lib/legacy-env.sh"

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

API=18083
WEB=15175
BLOB=18084
logs="$root/apps/web/test-results/e2e-analytics-logs"

# shellcheck source=lib/e2e-processes.sh
. "$root/dev/lib/e2e-processes.sh"

if [ -z "${WRAPT_TEST_CLICKHOUSE_URL:-}" ]; then
  [ -z "${CI:-}" ] || fail "WRAPT_TEST_CLICKHOUSE_URL is not set, and CI runs these journeys"
  echo "== skipped: WRAPT_TEST_CLICKHOUSE_URL is not set, so there is no ClickHouse for the analytics journeys"
  exit 0
fi
command -v curl >/dev/null || fail "curl is required"
command -v psql >/dev/null || fail "psql is required"
command -v pnpm >/dev/null || fail "pnpm is required"

[ -n "${WRAPT__DB__URL:-}" ] || fail "WRAPT__DB__URL must name the main scratch database"
SERVER_BIN="${WRAPT_SERVER_BIN:-${CARGO_TARGET_DIR:-$root/target}/debug/wrapt-server}"
[ -x "$SERVER_BIN" ] || fail "server binary not executable: $SERVER_BIN"

for p in "$API" "$WEB" "$BLOB"; do
  if (exec 3<>"/dev/tcp/127.0.0.1/$p") 2>/dev/null; then
    fail "something already listens on 127.0.0.1:$p"
  fi
done

# <main database>_analytics, with the main URL's query string kept.
main_url="$WRAPT__DB__URL"
url_base="${main_url%%\?*}"
url_query="${main_url#"$url_base"}"
own_db="${url_base##*/}_analytics"
case "$own_db" in
  *[!A-Za-z0-9_]* | '') fail "unexpected database name '$own_db'" ;;
esac
own_url="${url_base%/*}/${own_db}${url_query}"

pids=()
db_created=0
tmp="$(mktemp -d)"

cleanup() {
  stop_started
  if [ "$db_created" = "1" ]; then
    psql "$main_url" -v ON_ERROR_STOP=1 -q \
      -c "DROP DATABASE IF EXISTS \"$own_db\" WITH (FORCE)" >/dev/null 2>&1 \
      || echo "warning: could not drop database $own_db" >&2
  fi
  rm -rf "$tmp"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

mkdir -p "$logs"

echo "== analytics journeys: the tracker, a country table and the database $own_db"
node sdks/analytics-web/scripts/build.mjs --out "$tmp/tracker"
node dev/lib/test-country-table.mjs "$tmp/country.mmdb"
psql "$main_url" -v ON_ERROR_STOP=1 -q -c "DROP DATABASE IF EXISTS \"$own_db\" WITH (FORCE)" \
  || fail "could not reach the main database to prepare $own_db"
psql "$main_url" -v ON_ERROR_STOP=1 -q -c "CREATE DATABASE \"$own_db\"" \
  || fail "could not create $own_db"
db_created=1

# One environment for the server and its commands, set whole and explicit; the settings of the main
# run that would lead elsewhere are removed.
server_env=(
  env -u WRAPT__SERVER__SANDBOX_LISTEN
  -u WRAPT_S3_ACCESS_KEY -u WRAPT_S3_SECRET_KEY -u WRAPT_S3_PORT
  WRAPT_ENV=development
  "WRAPT__SERVER__LISTEN=127.0.0.1:$API"
  "WRAPT__HTTP__APP_ORIGIN=http://localhost:$WEB"
  "WRAPT__IDENTITY__PUBLIC_ORIGIN=http://localhost:$WEB"
  WRAPT__IDENTITY__PASSWORD__ENABLED=true
  "WRAPT__DB__URL=$own_url"
  WRAPT__FILES__BACKEND=local
  "WRAPT__FILES__LOCAL__DIR=$tmp/files"
  "WRAPT__FILES__LOCAL__BLOB_LISTEN=127.0.0.1:$BLOB"
  "WRAPT__FILES__LOCAL__BLOB_ORIGIN=http://127.0.0.1:$BLOB"
  "WRAPT__CLICKHOUSE__URL=$WRAPT_TEST_CLICKHOUSE_URL"
  "WRAPT__CLICKHOUSE__USER=${WRAPT_TEST_CLICKHOUSE_USER:-default}"
  "WRAPT__CLICKHOUSE__PASSWORD=${WRAPT_TEST_CLICKHOUSE_PASSWORD:-}"
  WRAPT__ANALYTICS__COLLECTOR__ENABLED=true
  "WRAPT__ANALYTICS__COLLECTOR__POLICY_SIGNING_KEY=$(node -p 'require("crypto").randomBytes(32).toString("base64")')"
  "WRAPT__ANALYTICS__COLLECTOR__SCRIPTS_DIR=$tmp/tracker"
  "WRAPT__ANALYTICS__COLLECTOR__COUNTRY_DB=$tmp/country.mmdb"
)

"${server_env[@]}" "$SERVER_BIN" migrate >"$logs/migrate.log" 2>&1 \
  || { tail -n 30 "$logs/migrate.log" >&2; fail "migrate failed (see $logs/migrate.log)"; }
"${server_env[@]}" "$SERVER_BIN" fixtures load fixtures/people.json >"$logs/fixtures.log" 2>&1 \
  || { tail -n 30 "$logs/fixtures.log" >&2; fail "fixtures load failed (see $logs/fixtures.log)"; }
# As in the main run: it also completes what has to be there before somebody can make projects.
"${server_env[@]}" "$SERVER_BIN" seed >"$logs/seed.log" 2>&1 \
  || { tail -n 30 "$logs/seed.log" >&2; fail "seed failed (see $logs/seed.log)"; }

echo "== starting the server (127.0.0.1:$API) and Vite (localhost:$WEB)"
"${server_env[@]}" "$SERVER_BIN" serve --with-worker >"$logs/server.log" 2>&1 &
server_pid=$!
pids+=("$server_pid")

WRAPT_WEB_PORT="$WEB" WRAPT_API_URL="http://localhost:$API" \
  pnpm --filter web exec vite --port "$WEB" --strictPort >"$logs/vite.log" 2>&1 &
vite_pid=$!
pids+=("$vite_pid")

wait_for "http://127.0.0.1:$API/api/health/ready" "$server_pid" "analytics server" 120
wait_for "http://localhost:$WEB/" "$vite_pid" "analytics vite" 60

echo "== Playwright analytics journeys"
status=0
WRAPT_E2E_BASE_URL="http://localhost:$WEB" \
  WRAPT_E2E_API_URL="http://127.0.0.1:$API" \
  WRAPT_E2E_DB_URL="$own_url" \
  pnpm --filter web exec playwright test -c playwright.analytics.config.ts \
  || { echo "FAIL: Playwright analytics journeys" >&2; status=1; }

stop_started
if [ "$status" -eq 0 ]; then echo "== analytics journeys passed"; else echo "== analytics journeys FAILED" >&2; fi
exit "$status"
