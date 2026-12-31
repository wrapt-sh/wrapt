#!/usr/bin/env bash
# Helpers shared by the contract-test cases (sourced by every cases/*.sh).
#
# Case contract: exit 0 = pass, 77 = skipped, anything else = failed. tests/run.sh sets
#   IMAGE RUNID NET PRIV_OK TESTS_DIR UPDATE_GOLDEN
# Rules (plan D14): u- cases use Docker's default isolation (no --privileged, no added
# capabilities, no host mounts); p- cases need --privileged and run only where run.sh's
# isolation check passed. Nothing here bind-mounts a host path: fixtures go in with `docker cp`.
# Every resource is named wrapt-thread-test-<runid>-* and labelled, so run.sh removes it on exit.
# shellcheck disable=SC2317,SC2329  # helpers are called by the sourcing cases and t_check

set -uo pipefail

: "${IMAGE:?IMAGE is set by tests/run.sh}"
: "${RUNID:?RUNID is set by tests/run.sh}"
: "${TESTS_DIR:?TESTS_DIR is set by tests/run.sh}"
PREFIX="wrapt-thread-test-$RUNID"
NET="${NET:-$PREFIX-net}"
LBL=(--label "wrapt-thread-test=$RUNID")
# The Docker Hub pull-through proxy used as the test registry mirror (pinned by digest).
MIRROR_IMAGE="${MIRROR_IMAGE:-registry:3@sha256:01cd312e67026f06f5d89c3e133a4a9adc7cb9eeb9b1194e0b2954dfd770efd2}"

T_PASS=0
T_FAIL=0

t_ok() { T_PASS=$((T_PASS + 1)); printf '  ok   - %s\n' "$1"; }
# Consume all input: head can SIGPIPE a large printf under pipefail/errexit. Bound both lines and
# line length so a request body cannot swallow the CI log. Expected and actual get separate limits.
t_evidence() {
  printf '%s\n' "$1" | awk '
    NR <= 40 { print "         | " substr($0, 1, 4096) (length($0) > 4096 ? " ... [line truncated]" : "") }
    END { if (NR > 40) print "         | ... [" NR - 40 " more lines]" }
  '
}
t_fail() {
  T_FAIL=$((T_FAIL + 1))
  printf '  FAIL - %s\n' "$1"
  if [ -n "${2:-}" ]; then t_evidence "$2"; fi
}
# t_check <description> <command...>: passes when the command exits 0.
t_check() {
  local d="$1" out rc
  shift
  if out="$("$@" 2>&1)"; then t_ok "$d"; else
    rc=$?
    t_fail "$d" "exit status: $rc"$'\n'"$out"
  fi
}
# t_eq <description> <expected> <actual>
t_eq() {
  if [ "$2" = "$3" ]; then t_ok "$1"; else
    t_fail "$1"
    t_evidence "expected: $2"
    t_evidence "actual:   $3"
  fi
}
# t_fails <description> <command...>: passes when the command exits non-zero.
t_fails() {
  local d="$1" out
  shift
  if out="$("$@" 2>&1)"; then t_fail "$d (command succeeded)" "exit status: 0"$'\n'"$out"; else t_ok "$d"; fi
}
t_skip() {
  printf '  SKIP - %s\n' "$1"
  exit 77
}
# image_has_tool <id>: whether image.json of $IMAGE lists the harness tool (the anthropic layer installs `claude`, the
# upstream layer `opencode` and `cargo-binstall`, with Bun).
image_has_tool() {
  [ "$(docker run --rm --pull=never --entrypoint jq "$IMAGE" --arg t "$1" '[(.harness_tools // [])[] | select(.id == $t)] | length' /etc/wrapt/image.json 2>/dev/null)" != 0 ]
}
# layer_pin <layer> <tool id>: the pinned version of a layer's tool for the image's architecture, from the layer's manifest
# in the repository (the same file the image was built from).
layer_pin() {
  local arch
  arch="$(docker run --rm --pull=never --entrypoint jq "$IMAGE" -r .arch /etc/wrapt/image.json)"
  jq -r --arg id "$2" --arg a "$arch" '[.harness.tools[] | select(.id == $id and .arch == $a)][0].version' "$TESTS_DIR/../layers/$1/harness.json"
}
require_opencode() { image_has_tool opencode || t_skip "the image has no opencode (no upstream layer)"; }
t_done() {
  printf '  (%s passed, %s failed)\n' "$T_PASS" "$T_FAIL"
  [ "$T_FAIL" -eq 0 ]
  exit $?
}

# --- unprivileged containers (u- cases) ---------------------------------------------------------

# u_start <name> [docker run args...]: default isolation, no systemd; prints the container name.
u_start() {
  local name="$1" c
  shift
  c="$PREFIX-$name"
  docker run -d "${LBL[@]}" --name "$c" "$@" --entrypoint sleep "$IMAGE" infinity >/dev/null || return 1
  echo "$c"
}
# u_prepare <container>: what systemd would do at boot, by hand, as root.
u_prepare() {
  docker exec "$1" systemd-tmpfiles --create /etc/tmpfiles.d/wrapt.conf &&
    docker exec "$1" /usr/local/sbin/wrapt-data-init
}
dev_exec() { local c="$1"; shift; docker exec -u dev -w /data/workspace "$c" "$@"; }

# threadd writes runtime credentials as root (a new temporary file, dev 0600, then a rename over
# the old one), exactly like its secret_file writer. /run/wrapt is sticky and dev-writable (dev's
# tmux socket), so the kernel's protected_regular refuses root's O_CREAT on the existing dev-owned
# file; a rename is the only correct rewrite. Use this for initial delivery and rewrites.
write_agent_credentials() {
  docker exec -i -u root "$1" sh -c 'set -eu; umask 077; t=$(mktemp /run/wrapt/.agent-credentials.XXXXXX); cat > "$t"; chown dev:dev "$t"; chmod 0600 "$t"; mv -f "$t" /run/wrapt/agent-credentials.env'
}

# Root stand-in for threadd owns the bearer and port 874. It outlives every driver run and TUI;
# removing this case's container stops it. The dev-owned 0600 control socket is test-only.
start_mcp_forwarder() {
  local container="$1" token="${2:-fictional-wrapt-agent-token}"
  docker exec "$container" install -d -m 0755 /tmp/driver || return 1
  docker cp "$TESTS_DIR/driver/threadd-standin.mjs" "$container:/tmp/driver/threadd-standin.mjs" || return 1
  docker cp "$TESTS_DIR/driver/mcp-forwarder.mjs" "$container:/tmp/driver/mcp-forwarder.mjs" || return 1
  docker exec -d -u root -e "WRAPT_TOKEN=$token" "$container" sh -c \
    'exec node /tmp/driver/threadd-standin.mjs --forwarder >/run/wrapt/test-mcp-forwarder.log 2>&1' || return 1
  if ! docker exec -u root "$container" timeout 10 sh -c \
    'while [ ! -S /run/wrapt/test-mcp-forwarder.sock ]; do sleep 0.1; done; chown dev:dev /run/wrapt/test-mcp-forwarder.sock'; then
    docker exec "$container" cat /run/wrapt/test-mcp-forwarder.log >&2 || true
    return 1
  fi
}

# --- privileged containers (p- cases) -----------------------------------------------------------

# require_priv: skip the case unless run.sh's isolation check passed (plan D14).
require_priv() {
  if [ "${PRIV_OK:-0}" != 1 ]; then
    t_skip "privileged cases need an isolated host: ${PRIV_REASON:-isolation check did not pass}"
  fi
}
# p_start <name> [docker run args...]: the run contract of plan section 5.2; prints the container name.
p_start() {
  local name="$1" c v
  shift
  c="$PREFIX-$name"
  v="$PREFIX-$name-data"
  docker volume create "${LBL[@]}" "$v" >/dev/null || return 1
  docker run -d "${LBL[@]}" --name "$c" --hostname "$name" --privileged --cgroupns=private \
    --tmpfs /run --tmpfs /run/lock --network "$NET" -v "$v":/data "$@" "$IMAGE" >/dev/null || return 1
  echo "$c"
}
# p_wait_running <container> [seconds]: wait until systemd reports "running"; on failure print why.
p_wait_running() {
  local c="$1" limit="${2:-240}" i state=""
  for ((i = 0; i < limit; i += 2)); do
    state="$(docker exec "$c" systemctl is-system-running 2>/dev/null || true)"
    case "$state" in
      running) return 0 ;;
      degraded | maintenance | stopping) break ;;
    esac
    sleep 2
  done
  echo "systemctl is-system-running: ${state:-<no answer>}"
  docker exec "$c" systemctl --failed --no-pager --no-legend 2>&1 || true
  docker exec "$c" journalctl -b --no-pager -p warning 2>&1 | tail -40 || true
  return 1
}
# p_logs <container>: diagnostics for a failed privileged case.
p_diag() {
  docker exec "$1" systemctl --failed --no-pager 2>&1 | head -20
  docker exec "$1" journalctl -b --no-pager 2>&1 | tail -60
}

# ensure_mirror: start the registry:3 pull-through proxy of Docker Hub on the test network once;
# prints its host:port.
ensure_mirror() {
  local c="$PREFIX-mirror"
  if ! docker inspect "$c" >/dev/null 2>&1; then
    docker run -d "${LBL[@]}" --name "$c" --network "$NET" \
      -e REGISTRY_PROXY_REMOTEURL=https://registry-1.docker.io "$MIRROR_IMAGE" >/dev/null || return 1
  fi
  echo "$c:5000"
}

# --- the mock server (tests/mock-llm/server.mjs, plan D12) -----------------------------------------

MOCK_PORT=8080
MOCK_PROXY_PORT=3128  # the mock's recording forward proxy (CONNECT is recorded and refused)
# start_mock <name> [scenario.json on the host]: a second container from the image under test on the
# test network runs the mock (Node from the image, script and scenario by `docker cp`, no host
# mounts). Prints the container name; its address inside the network is `mock_url <container>`.
start_mock() {
  local name="$1" scenario="${2:-}" c i
  c="$PREFIX-$name"
  docker run -d "${LBL[@]}" --name "$c" --network "$NET" --entrypoint sleep "$IMAGE" infinity >/dev/null || return 1
  docker exec "$c" mkdir -p /tmp/mock || return 1
  docker cp "$TESTS_DIR/mock-llm/server.mjs" "$c:/tmp/mock/server.mjs" || return 1
  local args=(--port "$MOCK_PORT" --proxy-port "$MOCK_PROXY_PORT" --record /tmp/mock/requests.jsonl)
  # The scenarios for the model endpoints (G4): the marker in the prompt picks one.
  docker cp "$TESTS_DIR/mock-llm/scenarios" "$c:/tmp/mock/scenarios" || return 1
  args+=(--scenarios /tmp/mock/scenarios)
  if [ -n "$scenario" ]; then
    docker cp "$scenario" "$c:/tmp/mock/scenario.json" || return 1
    args+=(--scenario /tmp/mock/scenario.json)
  fi
  docker exec -d "$c" node /tmp/mock/server.mjs "${args[@]}" || return 1
  for ((i = 0; i < 30; i++)); do
    if docker exec "$c" curl -sf "http://127.0.0.1:$MOCK_PORT/_requests" >/dev/null 2>&1; then echo "$c"; return 0; fi
    sleep 1
  done
  echo "the mock did not start" >&2
  docker exec "$c" cat /tmp/mock/requests.jsonl 2>&1 | head -5 >&2
  return 1
}
# mock_url <container>: the base URL other containers on the test network use.
mock_url() { echo "http://$1:$MOCK_PORT"; }
# mock_requests <container>: every recorded request, one JSON object per line.
mock_requests() { docker exec "$1" curl -sf "http://127.0.0.1:$MOCK_PORT/_requests"; }

# --- golden files (plan D13) -------------------------------------------------------------------------
# golden_check <description> <name> <normalized json file>: compares with tests/golden/<name>.json;
# with run.sh --update-golden it rewrites the golden file instead (and reports it as updated).
golden_check() {
  local d="$1" g="$TESTS_DIR/golden/$2.json" f="$3" diff
  if [ "${UPDATE_GOLDEN:-0}" = 1 ]; then
    mkdir -p "$TESTS_DIR/golden" && jq -S . "$f" >"$g" && t_ok "$d (golden file rewritten)"
    return
  fi
  if [ ! -f "$g" ]; then
    t_fail "$d" "no golden file $g; run tests/run.sh --update-golden"
    golden_dump "$2" "$f"
    return
  fi
  if diff="$(diff <(jq -S . "$g") <(jq -S . "$f"))"; then t_ok "$d"; else t_fail "$d" "$diff"; golden_dump "$2" "$f"; fi
}
# golden_dump <name> <file>: the normalized stream in the log (CI has no other way to hand it back).
golden_dump() {
  printf '  ---- actual normalized stream %s (copy to tests/golden/%s.json) ----\n' "$1" "$1"
  jq -S . "$2" | sed 's/^/  | /'
  printf '  ---- end %s ----\n' "$1"
}
