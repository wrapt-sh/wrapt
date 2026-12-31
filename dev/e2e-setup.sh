#!/usr/bin/env bash
# The first-run setup journey from an empty database (plan OV1b E1). `dev/e2e.sh` calls
# this right after the binaries are built and before it exports any setting of the main run, so
# nothing of the main run is running yet and no main-run variable leaks in.
#
# An isolated topology, every setting explicit:
#   server  127.0.0.1:18082, public origin http://localhost:15174, development sign-in off, its own
#           database `<main database>_setup` (created, migrated, not seeded, dropped at the end),
#           no sandbox listener, no seat key, no store settings, no worker
#   Vite    127.0.0.1:15174, proxying /auth and /api to the server (/setup is the SPA's route)
# Then `playwright test -c playwright.setup.config.ts`. Stops exactly the processes it started and
# drops the database, also on failure. Exits with Playwright's status.
#
# Needs: WRAPT__DB__URL (the main scratch database), psql, curl, pnpm, and the server binary
# (WRAPT_SERVER_BIN, else target/debug/wrapt-server).
set -euo pipefail

# shellcheck source=lib/legacy-env.sh
. "${BASH_SOURCE[0]%/*}/lib/legacy-env.sh"

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

API=18082
WEB=15174
logs="$root/apps/web/test-results/e2e-setup-logs"

# shellcheck source=lib/e2e-processes.sh
. "$root/dev/lib/e2e-processes.sh"
command -v curl >/dev/null || fail "curl is required"
command -v psql >/dev/null || fail "psql is required"
command -v pnpm >/dev/null || fail "pnpm is required"

[ -n "${WRAPT__DB__URL:-}" ] || fail "WRAPT__DB__URL must name the main scratch database"
SERVER_BIN="${WRAPT_SERVER_BIN:-${CARGO_TARGET_DIR:-$root/target}/debug/wrapt-server}"
[ -x "$SERVER_BIN" ] || fail "server binary not executable: $SERVER_BIN"

for p in "$API" "$WEB"; do
  if (exec 3<>"/dev/tcp/127.0.0.1/$p") 2>/dev/null; then
    fail "something already listens on 127.0.0.1:$p"
  fi
done

# <main database>_setup, with the main URL's query string kept.
main_url="$WRAPT__DB__URL"
url_base="${main_url%%\?*}"
url_query="${main_url#"$url_base"}"
main_db="${url_base##*/}"
setup_db="${main_db}_setup"
case "$setup_db" in
  *[!A-Za-z0-9_]* | '') fail "unexpected database name '$setup_db'" ;;
esac
setup_url="${url_base%/*}/${setup_db}${url_query}"

pids=()
db_created=0

cleanup() {
  stop_started
  if [ "$db_created" = "1" ]; then
    psql "$main_url" -v ON_ERROR_STOP=1 -q \
      -c "DROP DATABASE IF EXISTS \"$setup_db\" WITH (FORCE)" >/dev/null 2>&1 \
      || echo "warning: could not drop database $setup_db" >&2
  fi
}
trap cleanup EXIT
trap 'exit 130' INT TERM

mkdir -p "$logs"

echo "== setup journey: creating and migrating $setup_db"
psql "$main_url" -v ON_ERROR_STOP=1 -q -c "DROP DATABASE IF EXISTS \"$setup_db\" WITH (FORCE)" \
  || fail "could not reach the main database to prepare $setup_db"
psql "$main_url" -v ON_ERROR_STOP=1 -q -c "CREATE DATABASE \"$setup_db\"" \
  || fail "could not create $setup_db"
db_created=1

# One environment for the server and its migrate, set whole and explicit. Nothing is inherited
# from the main run; the sandbox listener is removed, and no seat key or store setting is passed.
server_env=(
  env -u WRAPT__SERVER__SANDBOX_LISTEN
  WRAPT_ENV=development
  "WRAPT__SERVER__LISTEN=127.0.0.1:$API"
  "WRAPT__HTTP__APP_ORIGIN=http://localhost:$WEB"
  "WRAPT__IDENTITY__PUBLIC_ORIGIN=http://localhost:$WEB"
  "WRAPT__DB__URL=$setup_url"
)

"${server_env[@]}" "$SERVER_BIN" migrate >"$logs/migrate.log" 2>&1 \
  || { tail -n 30 "$logs/migrate.log" >&2; fail "migrate failed (see $logs/migrate.log)"; }

echo "== starting the server (127.0.0.1:$API) and Vite (localhost:$WEB)"
"${server_env[@]}" "$SERVER_BIN" serve >"$logs/server.log" 2>&1 &
server_pid=$!
pids+=("$server_pid")

if [ "${WRAPT_E2E_CORE:-}" = "1" ]; then
  export WRAPT_WEB_CORE=1
  pnpm --filter web routes:gen:core
fi
# Vite listens on 127.0.0.1 so that both spellings of the address reach it (the journey's last
# step opens 127.0.0.1). The proxy keeps Host and Origin as the browser sent them.
WRAPT_WEB_PORT="$WEB" WRAPT_API_URL="http://localhost:$API" \
  pnpm --filter web exec vite --host 127.0.0.1 --port "$WEB" --strictPort >"$logs/vite.log" 2>&1 &
vite_pid=$!
pids+=("$vite_pid")

wait_for "http://127.0.0.1:$API/api/health/ready" "$server_pid" "setup server" 120
wait_for "http://127.0.0.1:$WEB/" "$vite_pid" "setup vite" 60

echo "== Playwright setup journey"
status=0
WRAPT_E2E_SETUP_BASE_URL="http://localhost:$WEB" \
  pnpm --filter web exec playwright test -c playwright.setup.config.ts \
  || { echo "FAIL: Playwright setup journey" >&2; status=1; }

stop_started
if [ "$status" -eq 0 ]; then echo "== setup journey passed"; else echo "== setup journey FAILED" >&2; fi
exit "$status"
