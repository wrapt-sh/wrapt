#!/usr/bin/env bash
# u-45: a loop run (AG6e, the follow-up of the AG6d plan, §5.2) on the real wrapt-threadd and the
# real agent driver, with the network off. A loop run is a thread of kind "loop_run": no person is
# expected, its run prompt is the first input and the agent runs autonomously to the end of its turn.
# It proves, in one container with `--network none` (the mock model listens on loopback inside it):
#   - a loop_run binding naming a bundled skill starts the agent: start_agent is reported done;
#   - the run prompt, sent as an ordinary `send` command right behind the binding (before
#     start_agent can finish), is delivered once: one turn.started, a message.agent and
#     turn.completed done, and no approval.requested;
#   - a switch to the console is refused (a failed ack) and the session stays in chat;
#   - a second loop run naming a skill the image does not bundle fails start_agent with the
#     `unknown skill "<name>"` detail, threadd reports driver_failed, and no driver process runs.
# It is a u- case (default isolation, no systemd): threadd's `serve` needs only the runtime
# directories that u_prepare creates and root, exactly like the daemon the unit starts; the relay
# the stand-in drives is the real `wrapt-threadd relay`. p-20 covers the same daemon under systemd.
# Stand-in: tests/driver/control-standin.mjs --loop-run <container> <run|unknown-skill> <skill>.
# shellcheck source=../lib.sh
# shellcheck disable=SC2016,SC2317,SC2329  # container scripts; EXIT diagnostics
source "$(dirname "$0")/../lib.sh"

MOCK_LOOPBACK="http://127.0.0.1:$MOCK_PORT"
c=""

# Diagnostics on failure: threadd's own log and the mock's records (no request bodies or secrets).
diag() {
  [ -n "$c" ] || return 0
  printf '\n--- wrapt-threadd log (%s) ---\n' "$c"
  docker exec "$c" cat /tmp/threadd.log 2>&1 | tail -60 |
    sed -E 's/Bearer[[:space:]]+[^[:space:]]+/Bearer [redacted]/g; s/fictional-[A-Za-z0-9._~+\/=-]+/[redacted]/g' || true
  printf '\n--- mock requests ---\n'
  mock_requests "$c" 2>&1 | jq -c '{method,path,route,rejected}' 2>&1 | tail -20 || true
}

# run_loop <name> <run|unknown-skill> <skill>: one fresh offline container, the mock and threadd in it.
run_loop() {
  local name="$1" outcome="$2" skill="$3" scenario out rc i
  c="$(u_start "looprun-$name" --network none)" || { t_fail "$name: start container"; return 1; }
  u_prepare "$c" >/dev/null 2>&1 || { t_fail "$name: u_prepare" "$(u_prepare "$c" 2>&1)"; return 1; }

  scenario="$(mktemp)"
  printf '%s\n' '{"name":"loop-run","marker":"[[scenario:loop-run]]","steps":[{"text":"loop run agent response."}]}' >"$scenario"
  if ! { docker exec "$c" mkdir -p /tmp/mock &&
    docker cp "$TESTS_DIR/mock-llm/server.mjs" "$c:/tmp/mock/server.mjs" &&
    docker cp "$TESTS_DIR/mock-llm/scenarios" "$c:/tmp/mock/scenarios" &&
    docker cp "$scenario" "$c:/tmp/mock/scenario.json"; }; then
    rm -f "$scenario"; t_fail "$name: stage the mock"; return 1
  fi
  rm -f "$scenario"
  t_check "$name: start the mock model on the container's loopback" docker exec -d "$c" node /tmp/mock/server.mjs \
    --port "$MOCK_PORT" --record /tmp/mock/requests.jsonl --scenarios /tmp/mock/scenarios --scenario /tmp/mock/scenario.json
  for ((i = 0; i < 30; i++)); do
    if docker exec "$c" curl -sf "$MOCK_LOOPBACK/_requests" >/dev/null 2>&1; then break; fi
    sleep 1
  done
  t_check "$name: the mock answers on loopback" docker exec "$c" curl -sf "$MOCK_LOOPBACK/_requests"

  # The agent's endpoints: the real SDK talks to the in-container mock.
  jq -nc --arg u "$MOCK_LOOPBACK" '{version:1, endpoints:{wrapt_url:$u,wrapt_mcp_url:($u+"/mcp")}}' |
    docker exec -i "$c" /usr/local/sbin/wrapt-apply-environment || { t_fail "$name: apply environment"; return 1; }
  printf 'ANTHROPIC_BASE_URL=%s\nTERM=xterm-256color\nLANG=C.UTF-8\n' "$MOCK_LOOPBACK" |
    docker exec -i "$c" sh -c 'cat >> /etc/wrapt/agent.env' || { t_fail "$name: agent.env"; return 1; }

  # The daemon the unit would start, as root; the stand-in's relay then connects to its control socket.
  t_check "$name: start the real wrapt-threadd" docker exec -d -u root "$c" sh -c 'exec wrapt-threadd serve >/tmp/threadd.log 2>&1'
  if ! docker exec "$c" timeout 30 sh -c 'until test -S /run/wrapt/threadd/control.sock; do sleep 0.2; done'; then
    t_fail "$name: threadd control socket"; return 1
  fi

  if out="$(node "$TESTS_DIR/driver/control-standin.mjs" --loop-run "$c" "$outcome" "$skill" 2>&1)"; then rc=0; else rc=$?; fi
  printf '%s\n' "$out"
  t_eq "$name: the scripted control plane's loop-run contract passes" "0" "$rc"
  [ "$rc" -eq 0 ] || diag
  docker rm -fv "$c" >/dev/null 2>&1 || true
  c=""
}

# An early return leaves the container for the failure report; run.sh removes it on exit anyway.
diag_on_exit() {
  local rc=$?
  if [ "$rc" -ne 0 ] && [ -n "$c" ]; then diag; fi
  return 0
}
trap diag_on_exit EXIT

# wrapt-context is a skill the base image bundles (the Wrapt plugin ships it to Claude Code).
run_loop started run wrapt-context
run_loop unknown-skill unknown-skill no-such-skill

t_done
