#!/usr/bin/env bash
# u-16-agent-base-environment: threadd starts every agent process (the chat driver and the agent it
# runs, the console agent, setup, git) from an empty environment with all of
# /etc/wrapt/environment.base, then agent.env and its dev identity (ADR-0051). So the base must
# carry the image's whole tool environment. With it alone, and the network off, the mise shims run
# the installed toolchains without installing anything, and the real driver sends its hello well
# within threadd's 10 s hello timeout. TH-6 (2026-10-26): threadd passed only PATH, the node shim
# downloaded Node into the empty dev home for about 27 s, and the driver missed the timeout five times.
# p-20 checks the same environment on the processes the real threadd starts.
# shellcheck source=../lib.sh
# shellcheck disable=SC2016  # single-quoted scripts run inside the container
source "$(dirname "$0")/../lib.sh"

# --network none: nothing below may download.
c="$(u_start agentbase --network none)" || { t_fail "start container"; t_done; }
u_prepare "$c" >/dev/null 2>&1 || t_fail "u_prepare" "$(u_prepare "$c" 2>&1)"

want() { docker exec "$c" bash -c ". /usr/local/lib/wrapt/lib/common.sh; version $1"; }
base="$(docker exec "$c" cat /etc/wrapt/environment.base)"
# threadd's reading of a line: NAME=value, one pair of surrounding quotes removed.
base_value() { sed -nE "s/^$1=\"?([^\"]*)\"?\$/\1/p" <<<"$base" | tail -1; }
# An agent process as threadd starts it: an empty environment, environment.base, the dev identity
# (agent.env adds only Wrapt endpoints, and the secrets are not needed here).
agent_exec() {
  docker exec -u dev -w /data/workspace "$c" /usr/bin/env -i /bin/bash -c '
    vars=()
    while IFS= read -r line; do
      case "$line" in "" | "#"*) continue ;; esac
      value="${line#*=}"
      case "$value" in \"*\") value="${value#\"}"; value="${value%\"}" ;; esac
      vars+=("${line%%=*}=$value")
    done </etc/wrapt/environment.base
    exec /usr/bin/env -i "${vars[@]}" HOME=/data/home USER=dev LOGNAME=dev SHELL=/bin/bash \
      CLAUDE_CONFIG_DIR=/data/home/.claude CODEX_HOME=/data/home/.codex "$@"' _ "$@"
}

# --- the base holds the image's tool environment ----------------------------------------------------
image_env="$(docker image inspect -f '{{range .Config.Env}}{{println .}}{{end}}' "$IMAGE" | sed '/^$/d')"
while IFS= read -r kv; do
  name="${kv%%=*}"
  case "$name" in container | PATH) continue ;; esac
  t_eq "environment.base has the image ENV's $name" "${kv#*=}" "$(base_value "$name")"
done <<<"$image_env"
base_path="$(base_value PATH)"
IFS=: read -r -a dirs <<<"$(sed -n 's/^PATH=//p' <<<"$image_env")"
for d in "${dirs[@]}"; do
  t_check "environment.base PATH has the image's $d" grep -qE "(^|:)$d(:|\$)" <<<"$base_path"
done
t_eq "environment.base has the system locale" "C.UTF-8" "$(base_value LANG)"
t_eq "environment.base names no credential" "" "$(cut -d= -f1 <<<"$base" | grep -iE 'token|secret|password|key|auth' || true)"
t_eq "environment.base holds no secret-looking value" "" "$(grep -E '(sk-ant-|ghp_|gho_|github_pat_|xox[bp]-|BEGIN [A-Z ]*PRIVATE)' <<<"$base" || true)"

# --- with it alone, the shims run the installed toolchains offline -----------------------------------
installs() { docker exec "$c" sh -c 'ls -d /opt/mise/installs/*/* | sort'; }
before="$(installs)"
t_eq "node is the image's default Node" "v$(want mise.node_default)" "$(agent_exec node --version 2>&1)"
t_check "cargo and python3 run" agent_exec sh -c 'cargo --version && python3 --version'
t_eq "the agent's locale and shell" "C.UTF-8 /bin/bash" "$(agent_exec sh -c 'printf "%s %s" "$LANG" "$SHELL"')"

# --- the real driver reaches its hello -----------------------------------------------------------------
# A stand-in for threadd's socket (it runs with the image ENV): it records the first line and hangs up,
# which ends the driver. The driver runs threadd's default --driver-command (crates/sandbox/threadd/src/cli.rs).
docker exec -i -u dev "$c" sh -c 'cat > /tmp/u16-listen.mjs' <<'JS'
import { createServer } from 'node:net';
import { writeFileSync } from 'node:fs';
const [path, out] = process.argv.slice(2);
const server = createServer(socket => {
  let text = '';
  socket.on('data', chunk => {
    text += chunk;
    const end = text.indexOf('\n');
    if (end >= 0) { writeFileSync(out, text.slice(0, end)); socket.destroy(); server.close(); }
  });
});
server.listen(path, () => writeFileSync(`${out}.ready`, ''));
JS
nonce="$(printf 'f%.0s' {1..64})"
t_check "start the socket stand-in" docker exec -d -u dev "$c" node /tmp/u16-listen.mjs /tmp/u16-driver.sock /tmp/u16-hello.json
t_check "the socket stand-in listens" docker exec "$c" timeout 10 sh -c 'until test -e /tmp/u16-hello.json.ready; do sleep 0.1; done'
run="$(agent_exec bash -c '
  start=$(date +%s%N)
  WRAPT_THREADD_SOCKET=/tmp/u16-driver.sock WRAPT_DRIVER_NONCE='"$nonce"' \
    timeout 10 node --disable-warning=ExperimentalWarning /opt/wrapt/agent-driver/src/main.ts
  rc=$?
  echo "$rc $(( ($(date +%s%N) - start) / 1000000 ))"' 2>&1 | tail -1)"
t_check "the driver ended within threadd's 10 s hello timeout" test "${run%% *}" != 124
printf '  info - the driver reached its hello and exited in %s ms\n' "${run##* }"
hello="$(docker exec "$c" cat /tmp/u16-hello.json 2>&1)"
t_eq "the driver sent its hello with the nonce" "hello true null" \
  "$(jq -r --arg n "$nonce" '"\(.t) \(.nonce == $n) \(.agent)"' <<<"$hello" 2>&1)"

# --- and mise installed nothing ---------------------------------------------------------------------
t_eq "mise installed nothing into the dev home" "absent" "$(docker exec "$c" sh -c 'test -e /data/home/.local/share/mise && echo present || echo absent')"
t_eq "mise installed nothing into /opt/mise" "$before" "$(installs)"

# --- control: the environment threadd gave before this case existed ----------------------------------
t_fails "control: with PATH alone the node shim cannot run offline" docker exec -u dev -w /data/workspace "$c" \
  /usr/bin/env -i PATH="$base_path" HOME=/data/home timeout 60 node --version

docker rm -f "$c" >/dev/null 2>&1 || true
t_done
