#!/usr/bin/env bash
# u-56-opencode-console (ADR-0118, OS5c-2): the real driver and the pinned OpenCode, chat and console in turn. OpenCode's
# terminal runs in tmux with what the driver says, as threadd's window does, and a person types in it; a stub model
# server (Anthropic Messages and OpenAI chat completions) answers. One conversation, every message once in what the core
# would store, also after an undo and a killed driver; no key in the commands of the agent, of a subagent or typed with
# "!"; another vendor and another conversation refused; nothing from the folders around the work is run; no process left.
# The work is done by driver/opencode-console.mjs, which also runs on a developer's computer.
# shellcheck source=../lib.sh
source "$(dirname "$0")/../lib.sh"

require_opencode
c="$(u_start console54)" || { t_fail "start container"; t_done; }
docker exec "$c" mkdir -p /tmp/driver
for script in opencode-console model-stub; do
  docker cp "$TESTS_DIR/driver/$script.mjs" "$c:/tmp/driver/$script.mjs" || { t_fail "copy the script"; t_done; }
done
out="$(docker exec -u dev -w /tmp -e HOME=/tmp -e USER=dev -e LANG=C.UTF-8 \
  -e DRIVER=/opt/wrapt/agent-driver/src/main.ts -e OPENCODE=/usr/local/bin/opencode "$c" \
  sh -c 'mkdir -p /tmp/c54 && exec timeout 420 node /tmp/driver/opencode-console.mjs /tmp/c54' 2>&1)" && rc=0 || rc=$?
while IFS= read -r line; do
  case "$line" in
    "ok "*) t_ok "${line#ok }" ;;
    "not ok "*) t_fail "${line#not ok }" ;;
  esac
done <<<"$out"
t_eq "the console run ends cleanly" "0" "$rc"
[ "$rc" = 0 ] || printf '%s\n' "$out" | tail -150
docker rm -f "$c" >/dev/null 2>&1 || true
t_done
