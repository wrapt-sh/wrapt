#!/usr/bin/env bash
# End-to-end run (plan KR10b D21): migrate and seed a scratch database, start the server with the
# worker and the Vite dev server, run the Playwright journeys, then the CLI step with a personal
# access token. Stops exactly the processes it started. Exits non-zero on any failure.
#
# Needs (environment):
#   WRAPT__DB__URL                 an existing scratch database; the default `workplace` database is
#                                    refused unless WRAPT_E2E_ALLOW_DEFAULT_DB=1 (CI only)
# Optional:
#   WRAPT_E2E_API_PORT             default 18080 (never 8080)
#   WRAPT_E2E_WEB_PORT             default 15173 (never 5173)
#   WRAPT_E2E_SANDBOX_PORT         default 18081: the sandbox listener the Threads journey plays the
#                                    control plane on (a service account made for the run)
#   WRAPT_SERVER_BIN, WRAPT_CLI_BIN   prebuilt binaries; otherwise built with cargo
#   WRAPT_E2E_PW_ARGS              extra Playwright arguments, for example a spec file (local runs)
#   WRAPT_TEST_CLICKHOUSE_URL, _USER, _PASSWORD   a ClickHouse for the analytics journeys
#                                    (dev/e2e-analytics.sh); without it they are left out
#   WRAPT_E2E_CORE=1               the web app and the server have no plugins (WRAPT_SERVER_BIN names such a
#                                    server): the journeys of the core run
#   WRAPT_E2E_CLI=1                also run the keychain CLI journey (CI; it writes to the OS keychain)
#   WRAPT_E2E_CHECK_PROXY_LOG=0    skip the check of the Vite log for proxy errors (on by default). Any HTTP proxy
#                                    error fails; a WebSocket reset fails unless the proxy recorder
#                                    (apps/web/vite-proxy-errors.ts) judged it a teardown reset
#   WRAPT_S3_ACCESS_KEY, WRAPT_S3_SECRET_KEY, WRAPT_S3_PORT  development Garage settings
#   WRAPT__FILES__S3__*           explicit store settings (override the development defaults)
set -euo pipefail

# Old HARNESS_ names still work for one release (ADR-0113, removed in RN2).
# shellcheck source=lib/legacy-env.sh
. "${BASH_SOURCE[0]%/*}/lib/legacy-env.sh"

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

API="${WRAPT_E2E_API_PORT:-18080}"
WEB="${WRAPT_E2E_WEB_PORT:-15173}"
SANDBOX="${WRAPT_E2E_SANDBOX_PORT:-18081}"
logs="$root/apps/web/test-results/e2e-logs"

# shellcheck source=lib/e2e-processes.sh
. "$root/dev/lib/e2e-processes.sh"
command -v curl >/dev/null || fail "curl is required"
command -v jq >/dev/null || fail "jq is required"
command -v pnpm >/dev/null || fail "pnpm is required"

# --- guards -----------------------------------------------------------------------------------

[ -n "${WRAPT__DB__URL:-}" ] || fail "WRAPT__DB__URL must name an existing scratch database"
db_name="${WRAPT__DB__URL%%\?*}"
db_name="${db_name##*/}"
if [ "$db_name" = "harness" ] && [ "${WRAPT_E2E_ALLOW_DEFAULT_DB:-}" != "1" ]; then
  fail "refusing the shared development database 'harness'; create a scratch database (or set WRAPT_E2E_ALLOW_DEFAULT_DB=1 on a throwaway server)"
fi
for p in "$API" "$WEB" "$SANDBOX"; do
  case "$p" in
    8080 | 5173) fail "port $p belongs to the development app; choose other ports" ;;
    '' | *[!0-9]*) fail "bad port '$p'" ;;
  esac
  if (exec 3<>"/dev/tcp/127.0.0.1/$p") 2>/dev/null; then
    fail "something already listens on 127.0.0.1:$p"
  fi
done

# --- binaries ---------------------------------------------------------------------------------

SERVER_BIN="${WRAPT_SERVER_BIN:-}"
CLI_BIN="${WRAPT_CLI_BIN:-}"
if [ -z "$SERVER_BIN" ] || [ -z "$CLI_BIN" ]; then
  echo "== building wrapt-server and wrapt-cli"
  cargo build --locked -p wrapt-server -p wrapt-cli
  target="${CARGO_TARGET_DIR:-$root/target}"
  [ -n "$SERVER_BIN" ] || SERVER_BIN="$target/debug/wrapt-server"
  [ -n "$CLI_BIN" ] || CLI_BIN="$target/debug/wrapt"
fi
[ -x "$SERVER_BIN" ] || fail "server binary not executable: $SERVER_BIN"
[ -x "$CLI_BIN" ] || fail "CLI binary not executable: $CLI_BIN"

# The first-run setup journey runs on its own empty database, server and Vite (OV1b E1), before any
# setting of the main run is exported and before anything is started. WRAPT_E2E_SKIP_SETUP=1 skips it.
if [ "${WRAPT_E2E_SKIP_SETUP:-}" != "1" ]; then
  echo "== setup journey (own server, database and Vite)"
  WRAPT_SERVER_BIN="$SERVER_BIN" "$root/dev/e2e-setup.sh" || fail "the setup journey failed"
fi

# The setups of Web and Product analytics need a server with ClickHouse and the collector, and the
# journeys below one without, so they have a server of their own too. Without the address of a
# ClickHouse they are left out, except under CI. WRAPT_E2E_SKIP_ANALYTICS=1 skips them.
if [ "${WRAPT_E2E_SKIP_ANALYTICS:-}" != "1" ] && [ "${WRAPT_E2E_CORE:-}" != "1" ]; then
  echo "== analytics journeys (own server, database and Vite)"
  WRAPT_SERVER_BIN="$SERVER_BIN" "$root/dev/e2e-analytics.sh" || fail "the analytics journeys failed"
fi

# --- processes --------------------------------------------------------------------------------

pids=()
tmp="$(mktemp -d)"

cleanup() {
  stop_started
  rm -rf "$tmp"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

mkdir -p "$logs"

export WRAPT_ENV=development
export WRAPT__SERVER__LISTEN="127.0.0.1:$API"
export WRAPT__HTTP__APP_ORIGIN="http://localhost:$WEB"
export WRAPT__IDENTITY__PUBLIC_ORIGIN="http://localhost:$WEB"
# People sign in the real way: through the login page with a password (fixtures/people.json).
export WRAPT__IDENTITY__PASSWORD__ENABLED=true
# The disposable-database override of this script also lets `fixtures load` and `seed` write to
# the default database (a throwaway server, CI only).
if [ "${WRAPT_E2E_ALLOW_DEFAULT_DB:-}" = "1" ]; then export WRAPT_FIXTURES_ALLOW_DEFAULT_DB=1; fi
# Forward optional store settings to migrate/seed/serve, without printing credentials.
for setting in WRAPT_S3_ACCESS_KEY WRAPT_S3_SECRET_KEY WRAPT_S3_PORT \
  WRAPT__FILES__S3__ENDPOINT WRAPT__FILES__S3__PUBLIC_ENDPOINT \
  WRAPT__FILES__S3__REGION WRAPT__FILES__S3__FORCE_PATH_STYLE \
  WRAPT__FILES__S3__ACCESS_KEY_ID WRAPT__FILES__S3__SECRET_ACCESS_KEY \
  WRAPT__FILES__S3__OPERATION_TIMEOUT_MS; do
  if [ -n "${!setting:-}" ]; then export "$setting"; fi
done
if { [ -n "${WRAPT_S3_ACCESS_KEY:-}" ] && [ -n "${WRAPT_S3_SECRET_KEY:-}" ]; } || \
  { [ -n "${WRAPT__FILES__S3__ACCESS_KEY_ID:-}" ] && [ -n "${WRAPT__FILES__S3__SECRET_ACCESS_KEY:-}" ]; }; then
  echo "== files store settings supplied for attachment journeys"
else
  echo "== no files store settings; the server will start, but attachment journeys need a store"
fi
# Every request of the suite comes from 127.0.0.1, so the anonymous auth bucket is raised here
# (the production default stays; KR10a's `api_auth` tests prove it).
# A quota is set whole (requests, window, burst): the nested struct has no per-field defaults.
export WRAPT__HTTP__RATE_LIMITS__ANONYMOUS_AUTH__REQUESTS=600
export WRAPT__HTTP__RATE_LIMITS__ANONYMOUS_AUTH__PER_SECONDS=60
export WRAPT__HTTP__RATE_LIMITS__ANONYMOUS_AUTH__BURST=600

# Threads (AG6b H1b): a fictional seat key so a credential can be stored, and a control-plane
# service account for the internal sandbox API, so the Threads journey can play the sandbox side
# (events, steps, state) without a real sandbox. The account is created after the migration.
export WRAPT__SERVER__SANDBOX_LISTEN="127.0.0.1:$SANDBOX"
export WRAPT__THREADS__SEAT_KEY="${WRAPT__THREADS__SEAT_KEY:-$(printf 'fictional-e2e-seat-key-32-bytes!' | base64)}"
# The seat probe calls this loopback port, where the Threads journey serves a stub of the
# provider's /v1/models; a fictional credential never goes to the real provider.
probe_port="$(node -e 'const s=require("net").createServer().listen(0,"127.0.0.1",()=>{console.log(s.address().port);s.close()})')"
export WRAPT__THREADS__SEAT_PROBE__ANTHROPIC="http://127.0.0.1:$probe_port"
# Home's Ask (HL6, ADR-0129): a fictional provider key and a loopback base URL, where the Home
# journey serves a scripted stub of the Messages API (`apps/web/e2e/support/ai.ts`). Only `serve`
# gets them (the seed calls no model); nothing reaches a real provider. With a key, `internet.search`
# is offered too (the CLI step's tool list below).
ai_port="$(node -e 'const s=require("net").createServer().listen(0,"127.0.0.1",()=>{console.log(s.address().port);s.close()})')"
control_plane="e2e-control-plane-$$"
export WRAPT__THREADS__CONTROL_PLANE_ACCOUNTS="$control_plane"
# The repositories a project may name (Admin > Projects picks from this allow-list). Fictional.
export WRAPT__THREADS__REPOS="${WRAPT__THREADS__REPOS:-acme-e2e/app,acme-e2e/site}"

echo "== migrate, load the fixture people and seed ($db_name)"
"$SERVER_BIN" migrate >"$logs/migrate.log" 2>&1 || { tail -n 30 "$logs/migrate.log" >&2; fail "migrate failed (see $logs/migrate.log)"; }
"$SERVER_BIN" fixtures load fixtures/people.json >"$logs/fixtures.log" 2>&1 || { tail -n 30 "$logs/fixtures.log" >&2; fail "fixtures load failed (see $logs/fixtures.log)"; }
"$SERVER_BIN" seed >"$logs/seed.log" 2>&1 || { tail -n 30 "$logs/seed.log" >&2; fail "seed failed (see $logs/seed.log)"; }

"$SERVER_BIN" service-accounts create --name "$control_plane" --scope sandbox:admin >"$tmp/control-plane.out" 2>"$logs/service-account.log" \
  || { tail -n 20 "$logs/service-account.log" >&2; fail "creating the control-plane service account failed"; }
sandbox_token="$(sed -n 's/^token: //p' "$tmp/control-plane.out")"
[ -n "$sandbox_token" ] || fail "no token in the service-account output"
rm -f "$tmp/control-plane.out"

echo "== starting the server (127.0.0.1:$API) and Vite (localhost:$WEB)"
WRAPT__AI__ANTHROPIC__API_KEY="$(printf 'fictional-e2e-ai-key' | base64)" \
  WRAPT__AI__ANTHROPIC__BASE_URL="http://127.0.0.1:$ai_port" \
  "$SERVER_BIN" serve --with-worker >"$logs/server.log" 2>&1 &
server_pid=$!
pids+=("$server_pid")

if [ "${WRAPT_E2E_CORE:-}" = "1" ]; then
  export WRAPT_WEB_CORE=1
  pnpm --filter web routes:gen:core
fi
rm -f "$logs/vite-proxy-ws.jsonl"
WRAPT_WEB_PORT="$WEB" WRAPT_API_URL="http://localhost:$API" \
  WRAPT_E2E_PROXY_RECORD="$logs/vite-proxy-ws.jsonl" \
  pnpm --filter web exec vite --port "$WEB" --strictPort >"$logs/vite.log" 2>&1 &
vite_pid=$!
pids+=("$vite_pid")

wait_for "http://127.0.0.1:$API/api/health/ready" "$server_pid" "server" 120
wait_for "http://localhost:$WEB/" "$vite_pid" "vite" 60

status=0

# --- Playwright -------------------------------------------------------------------------------

echo "== Playwright journeys"
# shellcheck disable=SC2086 # WRAPT_E2E_PW_ARGS is meant to split
WRAPT_E2E_BASE_URL="http://localhost:$WEB" \
  WRAPT_E2E_API_URL="http://127.0.0.1:$API" \
  WRAPT_CLI_BIN="$CLI_BIN" \
  WRAPT_E2E_PROBE_PORT="$probe_port" \
  WRAPT_E2E_AI_PORT="$ai_port" \
  WRAPT_E2E_SANDBOX_URL="http://127.0.0.1:$SANDBOX" \
  WRAPT_E2E_SANDBOX_TOKEN="$sandbox_token" \
  pnpm --filter web e2e ${WRAPT_E2E_PW_ARGS:-} || { echo "FAIL: Playwright journeys" >&2; status=1; }

# --- CLI step ---------------------------------------------------------------------------------

cli_step() {
  local base="http://127.0.0.1:$API" origin="http://localhost:$WEB"
  local jar="$tmp/cookies" code email password
  email="$(jq -r '[.[] | select(.role == "admin")][0].email' fixtures/people.json)"
  password="$(jq -r '[.[] | select(.role == "admin")][0].password' fixtures/people.json)"
  code="$(curl -s -o "$tmp/signin.out" -w '%{http_code}' -c "$jar" -H "Origin: $origin" \
    --data-urlencode "email=$email" --data-urlencode "password=$password" \
    --data-urlencode "return=/" "$base/auth/password/sign-in" || true)"
  [ "$code" = "303" ] || { echo "FAIL: password sign-in returned $code" >&2; return 1; }
  code="$(curl -s -o "$tmp/bootstrap.json" -w '%{http_code}' -b "$jar" "$base/api/v1/bootstrap" || true)"
  [ "$code" = "200" ] || { echo "FAIL: bootstrap returned $code" >&2; return 1; }
  local csrf
  csrf="$(jq -r '.csrf_token // empty' "$tmp/bootstrap.json")"
  [ -n "$csrf" ] || { echo "FAIL: bootstrap has no csrf_token" >&2; return 1; }

  # The response holds the token once; it goes to a file and is read into the environment of the
  # two CLI commands only. It is never echoed.
  code="$(curl -s -o "$tmp/pat.json" -w '%{http_code}' -b "$jar" -H "Origin: $origin" \
    -H "X-CSRF-Token: $csrf" -H 'Content-Type: application/json' \
    --data '{"name":"e2e-cli-step"}' "$base/api/v1/me/tokens" || true)"
  [ "$code" = "201" ] || { echo "FAIL: creating the PAT returned $code" >&2; return 1; }
  local pat_id
  pat_id="$(jq -r '.id' "$tmp/pat.json")"

  local rc=0
  cli_checks || rc=$?

  code="$(curl -s -o /dev/null -w '%{http_code}' -X DELETE -b "$jar" -H "Origin: $origin" \
    -H "X-CSRF-Token: $csrf" "$base/api/v1/me/tokens/$pat_id" || true)"
  case "$code" in
    200 | 204) echo "ok: PAT revoked" ;;
    *) echo "FAIL: revoking the PAT returned $code" >&2; rc=1 ;;
  esac
  rm -f "$tmp/pat.json"
  return "$rc"
}

cli_checks() {
  local base="http://127.0.0.1:$API" out="$tmp/cli.out" err="$tmp/cli.err" rc=0
  local token
  token="$(jq -r '.token' "$tmp/pat.json")"

  WRAPT_TOKEN="$token" "$CLI_BIN" whoami --server "$base" --format json >"$out" 2>"$err" || rc=$?
  if [ "$rc" -ne 0 ]; then
    echo "FAIL: wrapt whoami exited $rc: $(head -c 400 "$err")" >&2
    return 1
  fi
  jq -e --arg id "$maya_id" '.user.id == $id and .user.handle == "@maya"
      and .user.display_name == "Maya Lind" and .user.role == "admin"' "$out" >/dev/null \
    || { echo "FAIL: whoami is not Maya (admin): $(head -c 400 "$out")" >&2; return 1; }
  echo "ok: wrapt whoami is Maya (admin)"

  rc=0
  WRAPT_TOKEN="$token" "$CLI_BIN" tools list --server "$base" --format json >"$out" 2>"$err" || rc=$?
  if [ "$rc" -ne 0 ]; then
    echo "FAIL: wrapt tools list exited $rc: $(head -c 400 "$err")" >&2
    return 1
  fi
  if [ "${WRAPT_E2E_CORE:-}" = "1" ]; then
    jq -e '([.tools[].name | sub("_.*"; "")] | unique) == ["comments", "inbox", "internet", "links", "loops", "plugins", "review", "search", "threads", "wrapt"]' "$out" >/dev/null \
      || { echo "FAIL: the tools of a Wrapt without plugins are not the tools of the core: $(jq -c '[.tools[].name]' "$out" 2>/dev/null)" >&2; return 1; }
    echo "ok: wrapt tools list names only tools of the core"
    return 0
  fi
  jq -e '([.tools[].name] | sort) == ["ab_get_experiment", "ab_get_flags", "ab_get_results", "ab_plan_sample", "ab_propose_change", "ab_propose_experiment", "ab_search_experiments", "ab_submit_review", "boards_add_items", "boards_arrange_items", "boards_create_board", "boards_find", "boards_fit_frame", "boards_get", "boards_list", "boards_place_item", "boards_read_items", "boards_revert_edit", "boards_update_items", "campaigns_add_task", "campaigns_create", "campaigns_create_link", "campaigns_get", "campaigns_import_attendees", "campaigns_launch", "campaigns_leads", "campaigns_link_lead", "campaigns_list", "campaigns_log_feedback", "campaigns_partners", "campaigns_performance", "campaigns_propose_access", "campaigns_record_readout", "campaigns_record_spend", "campaigns_spend", "campaigns_stop", "campaigns_unlink_lead", "campaigns_update", "campaigns_upsert_partner", "comments_create", "comments_list", "crm_acknowledge_signal", "crm_add_contact", "crm_get_company", "crm_propose_field", "crm_propose_merge", "crm_search", "crm_set_next_action", "crm_timeline", "crm_update_stage", "crm_upsert_company", "inbox_list", "inbox_notify", "inbox_resolve", "internet_fetch", "internet_search", "links_list", "loops_create", "loops_get", "loops_get_run", "loops_list", "loops_list_runs", "loops_report_run", "loops_run", "loops_update", "meetings_add_draft", "meetings_get", "meetings_get_transcript", "meetings_list", "meetings_list_action_items", "meetings_list_decisions", "meetings_search", "meetings_set_recording", "meetings_share", "notes_attach", "notes_create", "notes_edit", "notes_get", "notes_list", "notes_revert_edit", "notes_search", "outreach_draft", "outreach_drafts", "plugins_list", "product_account_usage", "product_create_annotation", "product_describe", "product_funnel", "product_impact", "product_propose_event", "product_query", "product_query_metric", "product_retention", "product_user_activity", "revenue_get_cashflow", "revenue_get_cohorts", "revenue_get_customer", "revenue_get_summary", "revenue_list_movements", "revenue_propose_change", "revenue_search_customers", "review_feedback", "review_get", "review_propose", "search_query", "tasks_branch_name", "tasks_create", "tasks_edit_description", "tasks_get", "tasks_link", "tasks_search", "tasks_update", "threads_add_context", "threads_get", "threads_get_context", "threads_link_pr", "threads_post_message", "threads_request_approval", "threads_search", "web_attribution", "web_company_visits", "web_define_event", "web_define_goal", "web_describe", "web_funnel", "web_query", "web_realtime", "web_visitor_journey", "wrapt_get", "wrapt_whoami"]' "$out" >/dev/null \
    || { echo "FAIL: tools list is not exactly the core tools, internet_fetch and internet_search (AI is configured), the eight Loops tools, the ten CRM tools, the eight A/B Tests tools, the nine Meetings tools (six reads and three writes), the 22 MCP2 Tasks, Notes, Comments, Inbox and Review tools, the seven Threads tools, the ten Product tools (eight reads and two writes), the eight Web tools, the seven Revenue tools the eleven Boards tools and the twenty Campaigns tools (CM5b adds the five partner tools) and the two Outreach tools (ML1b) and the plugins_list tool (PL1b): $(jq -c '[.tools[].name]' "$out" 2>/dev/null)" >&2; return 1; }
  echo "ok: wrapt tools list names exactly the core tools, internet_fetch and internet_search, the eight Loops tools, the ten CRM tools, the eight A/B Tests tools, the nine Meetings tools (six reads and three writes), the 22 MCP2 Tasks, Notes, Comments, Inbox and Review tools, the seven Threads tools, the ten Product tools (eight reads and two writes), the eight Web tools, the seven Revenue tools and the eleven Boards tools"
}

maya_id="0192f000-0000-7000-8000-00000000d001"
echo "== CLI step (personal access token)"
cli_step || status=1

# --- proxy log --------------------------------------------------------------------------------

if [ "${WRAPT_E2E_CHECK_PROXY_LOG:-1}" != "0" ]; then
  node apps/web/scripts/e2e-proxy-check.ts "$logs/vite.log" "$logs/vite-proxy-ws.jsonl" || status=1
fi

stop_started
if [ "$status" -eq 0 ]; then echo "== e2e passed"; else echo "== e2e FAILED" >&2; fi
exit "$status"
