#!/usr/bin/env bash
# The service of the wrapt-dbt image (images/dbt/service) with the real dbt and a real ClickHouse,
# started the way compose.selfhost.yaml starts it: read-only, no capabilities, only /tmp to write.
# Needs what `run.sh schema` and `run.sh seed --reset --scenarios` leave in the ClickHouse container
# WRAPT_DBT_CH_CONTAINER, and WRAPT_DBT_CH_PASSWORD. It builds into its own databases
# (revenue_b9001, revenue_b9002) and drops them.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
RUN="$HERE/../run.sh"
IMAGE="${WRAPT_DBT_IMAGE:-wrapt-dbt:$(git -C "$HERE" rev-parse --short=12 HEAD)}"
CH="${WRAPT_DBT_CH_CONTAINER:?set WRAPT_DBT_CH_CONTAINER}"
CH_USER="${WRAPT_DBT_CH_USER:-harness}"
: "${WRAPT_DBT_CH_PASSWORD:?set WRAPT_DBT_CH_PASSWORD}"
SERVICE="wrapt-dbt-service-test-$$"
TOKEN="test-only-token-0123456789abcdef-0123"
failures=0
pass() { echo "ok $1"; }
fail() { echo "FAIL $1"; failures=$((failures + 1)); }
q() { CLICKHOUSE_PASSWORD="$WRAPT_DBT_CH_PASSWORD" docker exec -e CLICKHOUSE_PASSWORD "$CH" clickhouse-client --user "$CH_USER" -q "$1"; }
finish() {
  docker rm -f -v "$SERVICE" >/dev/null 2>&1 || true
  for db in revenue_b9001 revenue_b9002; do q "DROP DATABASE IF EXISTS $db SYNC" || true; done
}
trap finish EXIT

# call METHOD PATH [BODY]: prints `<status> <answer>`. The image has no curl.
call() {
  docker exec -e "TOKEN=$TOKEN" "$SERVICE" python -c '
import os, sys, urllib.error, urllib.request
method, path, body = sys.argv[1:4]
request = urllib.request.Request("http://127.0.0.1:8700" + path, body.encode() or None, method=method,
                                 headers={"Authorization": "Bearer " + os.environ["TOKEN"]})
try:
    answer = urllib.request.urlopen(request, timeout=60)
except urllib.error.HTTPError as error:
    answer = error
print(answer.status, answer.read().decode())' "$1" "$2" "${3:-}"
}
start() { # start DATABASE COMMAND: prints the id of the run
  call POST /runs "{\"build_db\": \"$1\", \"command\": $2, \"vars\": {\"raw_cutoff\": \"2100-01-01 00:00:00\"},
    \"timezone\": \"Europe/London\", \"settings\": {\"max_threads\": \"8\", \"max_memory_usage\": \"17179869184\", \"priority\": \"10\"}}" \
    | sed -n 's/^201 .*"id": "\([0-9a-f]*\)".*/\1/p'
}
wait_for() { # wait_for ID: prints the exit code
  local i answer
  for i in $(seq 1 600); do
    answer="$(call GET "/runs/$1")"
    case "$answer" in *exited*) printf '%s\n' "$answer" | sed 's/.*"code": \([0-9]*\).*/\1/'; return ;; "200 "*) sleep 2 ;; *) break ;; esac
  done
  echo "no exit code ($answer)"
}

WRAPT_DBT_SERVICE_TOKEN="$TOKEN" DBT_CLICKHOUSE_PASSWORD="$WRAPT_DBT_CH_PASSWORD" docker run -d --name "$SERVICE" \
  --init --read-only --tmpfs /tmp --cap-drop ALL --security-opt no-new-privileges:true \
  --network "container:$CH" -e WRAPT_DBT_SERVICE_TOKEN -e DBT_CLICKHOUSE_HOST=127.0.0.1 -e DBT_CLICKHOUSE_PORT=8123 \
  -e "DBT_CLICKHOUSE_USER=$CH_USER" -e DBT_CLICKHOUSE_PASSWORD \
  --entrypoint python "$IMAGE" /opt/wrapt-dbt/service/wrapt_dbt_service.py >/dev/null
for _ in $(seq 1 30); do call GET /health >/dev/null 2>&1 && break; sleep 1; done
if [ "$(call GET /health)" = '200 {"status": "ok"}' ]; then pass health; else fail health; docker logs "$SERVICE"; exit 1; fi

# A whole nightly build, with the numbers of the fictional data.
id="$(start revenue_b9001 '{"name": "build", "exclude": "tag:real_data"}')"
code="$(wait_for "$id")"
if [ "$code" = 0 ]; then pass build; else fail "build (got $code)"; docker logs "$SERVICE" 2>&1 | tail -30; fi
if call GET "/runs/$id/artefacts/run_results.json" | sed 1s/^200.// | python3 -c '
import json, sys
results = [r["status"] for r in json.load(sys.stdin)["results"]]
sys.exit(not (results.count("success") > 30 and results.count("pass") > 100) or "fail" in results or "error" in results)'
then pass run-results; else fail run-results; fi
case "$(call GET "/runs/$id/artefacts/manifest.json" | head -c 5)" in '200 {') pass manifest ;; *) fail manifest ;; esac
if DBT_BUILD_SCHEMA=revenue_b9001 "$RUN" check scenario-checks.sql; then pass numbers; else fail numbers; fi

# dbt itself fails: the tests of a build that is not there.
id="$(start revenue_b9002 '{"name": "test", "select": "tag:critical"}')"
code="$(wait_for "$id")"
if [ "$code" = 1 ]; then pass failing-tests; else fail "failing-tests (got $code)"; fi

# Stopped in the middle: the process is gone when the answer comes.
id="$(start revenue_b9002 '{"name": "run"}')"
sleep 5
case "$(call GET "/runs/$id")" in *running*) pass running ;; *) fail running ;; esac
case "$(call POST /stop '{"build_db": "revenue_b9002"}')" in 200*) pass stop ;; *) fail stop ;; esac
if docker top "$SERVICE" | grep -q '[/ ]dbt '; then fail nothing-left; else pass nothing-left; fi
case "$(call GET "/runs/$id")" in 404*unknown_run*) pass forgotten ;; *) fail forgotten ;; esac

if docker logs "$SERVICE" 2>&1 | grep -qF -e "$TOKEN" -e "$WRAPT_DBT_CH_PASSWORD"; then fail no-secret-in-the-log; else pass no-secret-in-the-log; fi

[ "$failures" = 0 ] || { echo "$failures failure(s)"; exit 1; }
echo "all passed"
