# shellcheck shell=bash
# Sourced by the scripts of the end-to-end journeys (dev/e2e.sh, dev/e2e-setup.sh,
# dev/e2e-analytics.sh): starting is theirs, these functions wait for what they started and stop
# exactly that. They use the caller's `pids` (started processes) and `logs` (the folder of the logs).

fail() { echo "FAIL: $*" >&2; exit 1; }

# Every descendant of $1 (children first), found through the parent links of the process table.
descendants() {
  local child
  for child in $(pgrep -P "$1" 2>/dev/null || true); do
    descendants "$child"
    echo "$child"
  done
}

stop_started() {
  local pid victim
  for pid in ${pids[@]+"${pids[@]}"}; do
    for victim in $(descendants "$pid") "$pid"; do
      kill "$victim" 2>/dev/null || true
    done
    # Bounded wait for the exit, then a forced stop of the same PIDs.
    for _ in $(seq 1 50); do
      kill -0 "$pid" 2>/dev/null || break
      sleep 0.1
    done
    for victim in $(descendants "$pid") "$pid"; do
      kill -9 "$victim" 2>/dev/null || true
    done
    wait "$pid" 2>/dev/null || true
  done
  pids=()
}

wait_for() { # url pid label seconds
  local url="$1" pid="$2" label="$3" limit="$4" code=""
  for _ in $(seq 1 "$limit"); do
    kill -0 "$pid" 2>/dev/null || fail "$label exited early (see $logs)"
    code="$(curl -s -o /dev/null -w '%{http_code}' "$url" || true)"
    [ "$code" = "200" ] && { echo "ok: $label is up"; return 0; }
    sleep 1
  done
  fail "$label did not answer 200 at $url within ${limit}s (last: ${code:-none})"
}
